//! 5 出口全局敏感信息脱敏引擎（`Redactor`，守卫 INV-04）。
//!
//! 统一为 ① 游戏日志 ② 工具结果与外置产物 ③ 会话 JSONL ④ LLM 请求 ⑤ 崩溃导出 ZIP 提供一致脱敏：
//! 先以 `LeftmostLongest` Aho-Corasick 自动机精确遮蔽已登记秘密，再遮蔽代理 URL 账密、命令行/Bearer/野生令牌与 `<USER_HOME>`。

mod exits;

use std::fmt;
use std::sync::{Arc, LazyLock, RwLock};

use aho_corasick::{AhoCorasick, MatchKind};
use directories::BaseDirs;
use regex::{Captures, Regex, RegexBuilder};

use crate::types::RedactedSecret;

pub use exits::{redact_single_url, redact_urls_in_text, MAX_STREAM_LINE_BYTES};

/// 统一的 5 大对外文本出口标识（所有出口共享同一实时秘密词典与结构化脱敏策略）。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RedactionExit {
    /// 游戏进程实时标准输出/错误日志流。
    GameLog,
    /// 工具返回结果与落盘外置大产物（`artifact`）。
    ToolResult,
    /// 会话持久化日记（Session JSONL）。
    SessionJsonl,
    /// 发往远端大模型的请求载荷。
    LlmRequest,
    /// 崩溃诊断导出 ZIP 内的全部文本文件。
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

/// 线程安全的共享脱敏器（克隆句柄共享同一实时秘密词典，`Debug` 输出永不打印任何词典内容）。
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
    /// 指定宿主机用户主目录构造脱敏器（自动预编译正反斜杠、双反斜杠转义与 URL 编码变体以替换为 `<USER_HOME>`）。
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

    /// 在秘密值可能接触任何出口前将其注册进实时词典（空串忽略）。
    pub fn register(&self, kind: &str, secret: &str) {
        self.register_batch(&[(kind, secret)]);
    }

    /// 批量登记 `(kind, secret)`：先在读锁下快检是否全部已存在（全命中零写锁开销），有新秘密时去重并仅重建一次 `AhoCorasick`。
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

    /// 对单段文本依次执行已登记词典匹配与结构化规则（代理 URL、`--accessToken`/`Bearer`、野生密钥、`<USER_HOME>`）脱敏。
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

    /// 按指定出口对文本执行全局脱敏。
    pub fn redact_for_exit(&self, _exit: RedactionExit, text: &str) -> String {
        self.redact_line(text)
    }
}

/// 使用共享 `Redactor` 清洗单段字符串的便捷函数。
pub fn redact_line(redactor: &Redactor, text: &str) -> String {
    redactor.redact_line(text)
}

#[cfg(test)]
#[path = "../tests/redactor.rs"]
mod tests;
