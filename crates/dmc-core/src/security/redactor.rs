//! Shared text redaction for game logs, tool outputs/artifacts, session journals,
//! outbound model requests and individual text files in crash exports.

use std::fmt;
use std::io::{ErrorKind, Read, Write};
use std::sync::{Arc, LazyLock, RwLock};

use aho_corasick::{AhoCorasick, MatchKind};
use directories::BaseDirs;
use regex::{Captures, Regex, RegexBuilder};

use crate::error::DmcResult;
use crate::types::RedactedSecret;

/// Every public text exit uses the same policy and live secret dictionary.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RedactionExit {
    GameLog,
    ToolResult,
    SessionJsonl,
    LlmRequest,
    CrashExport,
}

#[derive(Default)]
struct Dictionary {
    entries: Vec<(RedactedSecret, String)>,
    matcher: Option<AhoCorasick>,
}

impl Dictionary {
    /// Only commit starts for which even the longest registered match can be decided.
    /// A match may consume bytes beyond that boundary.
    fn replace_prefix(&self, input: &[u8], eof: bool, out: &mut Vec<u8>) -> usize {
        let Some(matcher) = &self.matcher else {
            out.extend_from_slice(input);
            return input.len();
        };
        let boundary = if eof {
            input.len()
        } else {
            input.len().saturating_sub(matcher.max_pattern_len() - 1)
        };
        if boundary == 0 {
            return 0;
        }

        let mut consumed = 0;
        for found in matcher
            .find_iter(input)
            .take_while(|m| m.start() < boundary)
        {
            out.extend_from_slice(&input[consumed..found.start()]);
            out.extend_from_slice(self.entries[found.pattern().as_usize()].1.as_bytes());
            consumed = found.end();
        }
        if consumed < boundary {
            out.extend_from_slice(&input[consumed..boundary]);
            consumed = boundary;
        }
        consumed
    }
}

/// Clones share registrations. Formatting a redactor never formats its dictionary.
#[derive(Clone)]
pub struct Redactor {
    dictionary: Arc<RwLock<Dictionary>>,
    home: Option<Regex>,
}

impl fmt::Debug for Redactor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Redactor").finish_non_exhaustive()
    }
}

impl Default for Redactor {
    fn default() -> Self {
        let dirs = BaseDirs::new();
        Self::with_home(
            dirs.as_ref()
                .and_then(|d| d.home_dir().to_str())
                .unwrap_or(""),
        )
    }
}

fn url_encode_path(path: &str, keep_separators: bool) -> String {
    use std::fmt::Write as _;
    let mut encoded = String::new();
    for &byte in path.as_bytes() {
        if byte.is_ascii_alphanumeric()
            || b"-._~".contains(&byte)
            || (keep_separators && b"/:".contains(&byte))
        {
            encoded.push(byte as char);
        } else {
            write!(encoded, "%{byte:02X}").unwrap();
        }
    }
    encoded
}

static AUTHORITY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)(https?://|socks5h?://)([^/\s?#"\\]+)"#).unwrap());
static COMMAND_TOKEN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)(--accessToken(?:[ \t]+|=|["'][ \t]*,[ \t]*)["']?|\bBearer[ \t]+)([^\s"',\]\}]+)"#,
    )
    .unwrap()
});
static WILD_TOKEN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b(?:eyJ[A-Za-z0-9_-]*\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+|sk-[A-Za-z0-9_-]+|ghp_[A-Za-z0-9]+)")
        .unwrap()
});

impl Redactor {
    pub fn with_home(home: &str) -> Self {
        let slash = home.replace('\\', "/");
        let slash = slash.trim_end_matches('/');
        let home = if slash.is_empty() {
            None
        } else {
            let backslash = slash.replace('/', "\\");
            let mut variants = vec![
                slash.to_owned(),
                backslash.clone(),
                backslash.replace('\\', "\\\\"),
                url_encode_path(slash, true),
                url_encode_path(slash, false),
                url_encode_path(&backslash, false),
            ];
            variants.sort_unstable_by_key(|s| std::cmp::Reverse(s.len()));
            variants.dedup();
            let pattern = variants
                .iter()
                .map(|s| regex::escape(s))
                .collect::<Vec<_>>()
                .join("|");
            Some(
                RegexBuilder::new(&pattern)
                    .case_insensitive(true)
                    .build()
                    .expect("literal home path"),
            )
        };
        Self {
            dictionary: Arc::default(),
            home,
        }
    }

    /// Register each decrypted or newly issued value before it can reach an exit.
    pub fn register(&self, kind: &str, secret: &str) {
        if secret.is_empty() {
            return;
        }
        let mut dict = self.dictionary.write().unwrap();
        if dict
            .entries
            .iter()
            .any(|(entry, _)| entry.expose_secret() == secret)
        {
            return;
        }
        // Labels are diagnostic categories and must remain plain marker text.
        let kind = if !kind.is_empty()
            && kind.len() <= 48
            && kind.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            kind
        } else {
            "secret"
        };
        dict.entries
            .push((RedactedSecret::new(secret), format!("<REDACTED:{kind}>")));
        dict.entries
            .sort_by_key(|(entry, _)| std::cmp::Reverse(entry.expose_secret().len()));
        dict.matcher = Some(
            AhoCorasick::builder()
                .match_kind(MatchKind::LeftmostLongest)
                .build(dict.entries.iter().map(|(entry, _)| entry.expose_secret()))
                .expect("secret dictionary capacity"),
        );
    }

    pub fn redact_line(&self, line: &str) -> String {
        let mut registered = Vec::new();
        self.dictionary
            .read()
            .unwrap()
            .replace_prefix(line.as_bytes(), true, &mut registered);
        self.redact_structured(std::str::from_utf8(&registered).expect("UTF-8 redaction markers"))
    }

    fn redact_structured(&self, registered: &str) -> String {
        let proxies = AUTHORITY.replace_all(registered, |m: &Captures<'_>| {
            let authority = &m[2];
            match authority.rfind('@') {
                Some(pos) => format!("{}<REDACTED:proxy_auth>{}", &m[1], &authority[pos..]),
                None => m[0].to_owned(),
            }
        });
        let arguments = COMMAND_TOKEN.replace_all(&proxies, |m: &Captures<'_>| {
            if m[2]
                .strip_prefix("<REDACTED:")
                .and_then(|s| s.strip_suffix('>'))
                .is_some_and(|kind| {
                    !kind.is_empty() && kind.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                })
            {
                return m[0].to_owned();
            }
            let kind = if m[1].starts_with("--") {
                "mc_token"
            } else {
                "token"
            };
            format!("{}<REDACTED:{kind}>", &m[1])
        });
        let wild = WILD_TOKEN.replace_all(&arguments, |m: &Captures<'_>| {
            if m[0].starts_with("sk-") {
                "<REDACTED:api_key>"
            } else if m[0].starts_with("ghp_") {
                "<REDACTED:token>"
            } else {
                "<REDACTED:jwt>"
            }
        });
        match &self.home {
            Some(pattern) => pattern.replace_all(&wild, "<USER_HOME>").into_owned(),
            None => wild.into_owned(),
        }
    }

    pub fn redact_for_exit(&self, _exit: RedactionExit, text: &str) -> String {
        self.redact_line(text)
    }

    /// Replace registered secrets across arbitrary reads, then apply structural rules to
    /// complete redacted lines. Buffers scale with the longest secret and longest line,
    /// independent of total archive or log size. Original line endings outside secrets survive.
    pub fn redact_stream(&self, mut reader: impl Read, mut writer: impl Write) -> DmcResult<()> {
        let mut chunk = [0u8; 8192];
        let mut pending = Vec::new();
        let mut registered = Vec::new();
        let mut line = Vec::new();
        loop {
            let count = match reader.read(&mut chunk) {
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                result => result?,
            };
            pending.extend_from_slice(&chunk[..count]);
            registered.clear();
            let consumed = self.dictionary.read().unwrap().replace_prefix(
                &pending,
                count == 0,
                &mut registered,
            );
            pending.drain(..consumed);
            for piece in registered.split_inclusive(|&b| b == b'\n') {
                line.extend_from_slice(piece);
                if piece.ends_with(b"\n") {
                    writer.write_all(
                        self.redact_structured(&String::from_utf8_lossy(&line))
                            .as_bytes(),
                    )?;
                    line.clear();
                }
            }
            if count == 0 {
                writer.write_all(
                    self.redact_structured(&String::from_utf8_lossy(&line))
                        .as_bytes(),
                )?;
                return Ok(());
            }
        }
    }
}

/// Clean a single text payload using the application's shared dictionary.
pub fn redact_line(redactor: &Redactor, text: &str) -> String {
    redactor.redact_line(text)
}

#[cfg(test)]
#[path = "tests/redactor.rs"]
mod tests;
