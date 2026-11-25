//! 按固定顺序应用结构化脱敏规则，仅在实际替换时构造输出。

use std::borrow::Cow;
use std::ops::Range;
use std::sync::LazyLock;

use regex::{Match, Regex};

use super::{exits::redact_urls_cow, Redactor};

// 两处共享同一前缀，以保持带引号的 JSON 参数及 Unicode 大小写匹配一致。
const COMMAND_PREFIX: &str =
    r#"(?i)(?:--accessToken(?:[ \t]+|=|["'][ \t]*,[ \t]*)["']?|\bBearer[ \t]+)"#;
static PREFIX: LazyLock<Regex> = LazyLock::new(|| Regex::new(COMMAND_PREFIX).unwrap());
static COMMAND_TOKEN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&[COMMAND_PREFIX, r#"[^\s"',\]\}]+"#].concat()).unwrap());
static WILD_TOKEN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b(?:eyJ[A-Za-z0-9_-]*\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+|sk-[A-Za-z0-9_-]+|ghp_[A-Za-z0-9]+)")
        .unwrap()
});

/// 将不重叠的匹配区间替换为标记；空迭代器直接沿用输入。
pub(super) fn replace_ranges<'a, 'm>(
    input: &'a str,
    replacements: impl Iterator<Item = (Range<usize>, &'m str)>,
) -> Cow<'a, str> {
    let mut output = None;
    let mut end = 0;
    for (range, marker) in replacements {
        let buffer = output.get_or_insert_with(|| String::with_capacity(input.len()));
        buffer.push_str(&input[end..range.start]);
        buffer.push_str(marker);
        end = range.end;
    }
    match output {
        Some(mut buffer) => {
            buffer.push_str(&input[end..]);
            Cow::Owned(buffer)
        }
        None => Cow::Borrowed(input),
    }
}

fn argument_value(m: Match<'_>) -> Option<(Range<usize>, &'static str)> {
    let argument = m.as_str();
    let offset = PREFIX.find(argument).expect("matched command prefix").end();
    let value = &argument[offset..];
    if value
        .strip_prefix("<REDACTED:")
        .and_then(|s| s.strip_suffix('>'))
        .is_some_and(|kind| {
            !kind.is_empty() && kind.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        })
    {
        return None;
    }
    let marker = if argument.starts_with("--") {
        "<REDACTED:mc_token>"
    } else {
        "<REDACTED:token>"
    };
    Some((m.start() + offset..m.end(), marker))
}

impl Redactor {
    /// 已登记秘密替换后，依次检查代理、命令行、令牌与主目录。
    pub(super) fn redact_structured<'a>(&self, mut text: Cow<'a, str>) -> Cow<'a, str> {
        if let Cow::Owned(masked) = redact_urls_cow(&text) {
            text = Cow::Owned(masked);
        }
        let arguments = COMMAND_TOKEN.find_iter(&text).filter_map(argument_value);
        if let Cow::Owned(masked) = replace_ranges(&text, arguments) {
            text = Cow::Owned(masked);
        }
        let tokens = WILD_TOKEN.find_iter(&text).map(|m| {
            let marker = if m.as_str().starts_with("sk-") {
                "<REDACTED:api_key>"
            } else if m.as_str().starts_with("ghp_") {
                "<REDACTED:token>"
            } else {
                "<REDACTED:jwt>"
            };
            (m.range(), marker)
        });
        if let Cow::Owned(masked) = replace_ranges(&text, tokens) {
            text = Cow::Owned(masked);
        }
        if let Some(pattern) = &self.home {
            if let Cow::Owned(masked) = pattern.replace_all(&text, "<USER_HOME>") {
                text = Cow::Owned(masked);
            }
        }
        text
    }
}
