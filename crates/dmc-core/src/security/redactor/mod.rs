//! Shared text redaction for game logs, tool outputs/artifacts, session journals,
//! outbound model requests and individual text files in crash exports (INV-04).
//! 5 出口全局脱敏引擎：Aho-Corasick 批量词典（单次构建）+ 结构化令牌/代理账密/`<USER_HOME>` 遮蔽。

mod exits;

use std::fmt;
use std::sync::{Arc, LazyLock, RwLock};

use aho_corasick::{AhoCorasick, MatchKind};
use directories::BaseDirs;
use regex::{Captures, Regex, RegexBuilder};

use crate::types::RedactedSecret;

pub use exits::{redact_single_url, redact_urls_in_text, MAX_STREAM_LINE_BYTES};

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
pub(super) struct Dictionary {
    entries: Vec<(RedactedSecret, String)>,
    matcher: Option<AhoCorasick>,
}

impl Dictionary {
    /// Only commit starts for which even the longest registered match can be decided.
    /// A match may consume bytes beyond that boundary.
    pub(super) fn replace_prefix(&self, input: &[u8], eof: bool, out: &mut Vec<u8>) -> usize {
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
    pub(super) dictionary: Arc<RwLock<Dictionary>>,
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

fn sanitize_kind(kind: &str) -> &str {
    if !kind.is_empty()
        && kind.len() <= 48
        && kind.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        kind
    } else {
        "secret"
    }
}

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
        self.register_batch(&[(kind, secret)]);
    }

    /// Registers a batch of `(kind, secret)` pairs, deduplicating first and rebuilding the
    /// Aho-Corasick automaton at most once (and taking only a read lock when all already exist, B4).
    pub fn register_batch(&self, items: &[(&str, &str)]) {
        if items.iter().all(|(_, secret)| secret.is_empty()) {
            return;
        }
        {
            let dict = self.dictionary.read().unwrap();
            let all_known =
                items
                    .iter()
                    .filter(|(_, secret)| !secret.is_empty())
                    .all(|(_, secret)| {
                        dict.entries
                            .iter()
                            .any(|(entry, _)| entry.expose_secret() == *secret)
                    });
            if all_known {
                return;
            }
        }

        let mut dict = self.dictionary.write().unwrap();
        let mut added = false;
        for &(kind, secret) in items {
            if secret.is_empty() {
                continue;
            }
            if dict
                .entries
                .iter()
                .any(|(entry, _)| entry.expose_secret() == secret)
            {
                continue;
            }
            let safe_kind = sanitize_kind(kind);
            dict.entries.push((
                RedactedSecret::new(secret),
                format!("<REDACTED:{safe_kind}>"),
            ));
            added = true;
        }

        if added {
            dict.entries
                .sort_by_key(|(entry, _)| std::cmp::Reverse(entry.expose_secret().len()));
            dict.matcher = Some(
                AhoCorasick::builder()
                    .match_kind(MatchKind::LeftmostLongest)
                    .build(dict.entries.iter().map(|(entry, _)| entry.expose_secret()))
                    .expect("secret dictionary capacity"),
            );
        }
    }

    pub fn redact_line(&self, line: &str) -> String {
        let mut registered = Vec::new();
        self.dictionary
            .read()
            .unwrap()
            .replace_prefix(line.as_bytes(), true, &mut registered);
        self.redact_structured(std::str::from_utf8(&registered).expect("UTF-8 redaction markers"))
    }

    pub(super) fn redact_structured(&self, registered: &str) -> String {
        let proxies = redact_urls_in_text(registered);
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
}

/// Clean a single text payload using the application's shared dictionary.
pub fn redact_line(redactor: &Redactor, text: &str) -> String {
    redactor.redact_line(text)
}

#[cfg(test)]
#[path = "../tests/redactor.rs"]
mod tests;
