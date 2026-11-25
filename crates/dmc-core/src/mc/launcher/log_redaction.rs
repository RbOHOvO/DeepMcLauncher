//! 对游戏日志应用实时全局词典与启动参数额外凭据清洗。

use std::borrow::Cow;
use std::sync::Arc;

use aho_corasick::{AhoCorasick, MatchKind};

use crate::security::{RedactionExit, Redactor};

/// 每条游戏 stdout/stderr 日志落盘与推送前必经的全局脱敏回调（INV-04）。
pub type LogRedactorFn = Arc<dyn Fn(&str) -> String + Send + Sync>;

/// 正常运行共享全局词典，并兼容独立进程启动者提供的自定义清洗回调。
pub(crate) enum GameLogRedactor {
    /// 启动器全局脱敏器。
    Shared(Arc<Redactor>),
    /// 独立启动者提供的脱敏回调。
    Callback(LogRedactorFn),
}

impl GameLogRedactor {
    fn redact<'a>(&self, text: &'a str) -> Cow<'a, str> {
        match self {
            Self::Shared(redactor) => redactor.redact_for_exit_cow(RedactionExit::GameLog, text),
            Self::Callback(redact) => Cow::Owned(redact(text)),
        }
    }
}

/// 仅对全局规则尚未覆盖的额外凭据构造备用匹配器。
pub(super) fn build_unregistered_secret_matcher(
    secrets_to_scrub: Vec<String>,
    redactor: &GameLogRedactor,
) -> Option<(AhoCorasick, Vec<&'static str>)> {
    let mut filtered: Vec<String> = secrets_to_scrub
        .into_iter()
        .filter(|s| !s.is_empty() && redactor.redact(s).contains(s.as_str()))
        .collect();
    if filtered.is_empty() {
        return None;
    }
    filtered.sort_by_key(|s| std::cmp::Reverse(s.len()));
    filtered.dedup();
    let replacements = vec!["<REDACTED:mc_token>"; filtered.len()];
    let ac = AhoCorasick::builder()
        .match_kind(MatchKind::LeftmostLongest)
        .build(&filtered)
        .ok()?;
    Some((ac, replacements))
}

/// 清洗管道中的完整行，无替换时把原有字符串交给批处理队列。
pub(super) fn scrub_line(
    raw: String,
    extra_matcher: Option<&(AhoCorasick, Vec<&'static str>)>,
    redactor: &GameLogRedactor,
) -> String {
    let line = redactor.redact(&raw);
    match extra_matcher {
        Some((ac, replacements)) if ac.is_match(line.as_bytes()) => {
            ac.replace_all(&line, replacements)
        }
        _ => match line {
            Cow::Borrowed(_) => raw,
            Cow::Owned(clean) => clean,
        },
    }
}
