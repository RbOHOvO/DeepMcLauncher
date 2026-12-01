//! 5 出口全局敏感信息脱敏引擎（`Redactor`，守卫 INV-04）。
//!
//! 统一为 ① 游戏日志 ② 工具结果与外置产物 ③ 会话 JSONL ④ LLM 请求 ⑤ 崩溃导出 ZIP 提供一致脱敏：
//! 先以 `LeftmostLongest` Aho-Corasick 自动机精确遮蔽已登记秘密，再遮蔽代理 URL 账密、命令行/Bearer/野生令牌与 `<USER_HOME>`。

mod dictionary;
mod exits;
mod rules;
mod stream;
mod window;

use std::borrow::Cow;
use std::fmt;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, RwLock};

use aho_corasick::{AhoCorasick, MatchKind};
use directories::BaseDirs;
use regex::{Regex, RegexBuilder};

use dictionary::Dictionary;

/// URL 账密清洗与流式脱敏预算。
pub use exits::{redact_single_url, redact_urls_in_text};
pub use stream::MAX_STREAM_LINE_BYTES;
pub(crate) use window::WindowSliceSpec;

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

#[derive(Clone)]
pub(super) enum HomeMatcher {
    Aho(AhoCorasick),
    Regex(Regex),
}

/// 线程安全的共享脱敏器（克隆句柄共享同一实时秘密词典，`Debug` 输出永不打印任何词典内容）。
#[derive(Clone)]
pub struct Redactor {
    dictionary: Arc<RwLock<Dictionary>>,
    revision: Arc<AtomicU64>,
    home: Option<HomeMatcher>,
    structured_prefilter: AhoCorasick,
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
    let mut encoded = String::with_capacity(path.len());
    for &byte in path.as_bytes() {
        if byte.is_ascii_alphanumeric()
            || b"-._~".contains(&byte)
            || (keep_separators && b"/:".contains(&byte))
        {
            encoded.push(byte as char);
        } else {
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}

impl Redactor {
    /// 指定宿主机用户主目录构造脱敏器（自动预编译正反斜杠、双反斜杠转义与 URL 编码变体以替换为 `<USER_HOME>`）。
    pub fn with_home(home: &str) -> Self {
        let slash = home.replace('\\', "/");
        let slash = slash.trim_end_matches('/');
        let (home, structured_prefilter) = if slash.is_empty() {
            (None, rules::structured_prefilter(&[]))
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
            let ascii_fold_safe = variants.iter().all(|variant| {
                variant
                    .chars()
                    .all(|ch| ch.is_ascii() || (!ch.is_uppercase() && !ch.is_lowercase()))
            });
            if ascii_fold_safe {
                let home = AhoCorasick::builder()
                    .ascii_case_insensitive(true)
                    .match_kind(MatchKind::LeftmostLongest)
                    .build(&variants)
                    .ok()
                    .map(HomeMatcher::Aho);
                (home, rules::structured_prefilter(&variants))
            } else {
                let pattern = variants
                    .iter()
                    .map(|s| regex::escape(s))
                    .collect::<Vec<_>>()
                    .join("|");
                let home = RegexBuilder::new(&pattern)
                    .case_insensitive(true)
                    .build()
                    .ok()
                    .map(HomeMatcher::Regex);
                (home, rules::structured_prefilter(&[]))
            }
        };
        Self {
            dictionary: Arc::default(),
            revision: Arc::default(),
            home,
            structured_prefilter,
        }
    }

    /// 按五出口共用规则清洗文本，返回独立字符串。
    pub fn redact_line(&self, line: &str) -> String {
        self.redact_for_exit(RedactionExit::GameLog, line)
    }

    /// 按指定出口对文本执行全局脱敏。
    pub fn redact_for_exit(&self, exit: RedactionExit, text: &str) -> String {
        self.redact_for_exit_cow(exit, text).into_owned()
    }

    /// Mask a complete document while retaining source line positions for paginated reads and search.
    pub(crate) fn redact_document_lines<'a>(&self, input: &'a str) -> Cow<'a, str> {
        let dict = self.dictionary.read().unwrap_or_else(|e| e.into_inner());
        let mut output = None;
        let mut end = 0;
        if let Some(matcher) = &dict.matcher {
            for found in matcher.find_iter(input) {
                let text = output.get_or_insert_with(|| String::with_capacity(input.len()));
                text.push_str(&input[end..found.start()]);
                let marker = &dict.entries[found.pattern().as_usize()].1;
                for piece in input[found.range()].split_inclusive('\n') {
                    text.push_str(marker);
                    if piece.ends_with("\r\n") {
                        text.push('\r');
                    }
                    if piece.ends_with('\n') {
                        text.push('\n');
                    }
                }
                end = found.end();
            }
        }
        drop(dict);
        self.redact_structured(match output {
            Some(mut text) => {
                text.push_str(&input[end..]);
                Cow::Owned(text)
            }
            None => Cow::Borrowed(input),
        })
    }

    /// 按指定出口清洗文本，无需修改时借用输入。
    pub fn redact_for_exit_cow<'a>(&self, _exit: RedactionExit, input: &'a str) -> Cow<'a, str> {
        if input.is_empty() {
            return Cow::Borrowed(input);
        }
        // Registered secrets can be arbitrary text, including lines with no structured prefix.
        let registered = {
            let dict = self.dictionary.read().unwrap_or_else(|e| e.into_inner());
            match &dict.matcher {
                Some(matcher) => rules::replace_ranges(
                    input,
                    matcher
                        .find_iter(input)
                        .map(|m| (m.range(), dict.entries[m.pattern().as_usize()].1.as_str())),
                ),
                None => Cow::Borrowed(input),
            }
        };
        self.redact_structured(registered)
    }
}

/// 使用共享 `Redactor` 清洗单段字符串的便捷函数。
pub fn redact_line(redactor: &Redactor, text: &str) -> String {
    redactor.redact_line(text)
}

#[cfg(test)]
#[path = "../tests/redactor.rs"]
mod tests;

#[cfg(test)]
mod cow_tests;
