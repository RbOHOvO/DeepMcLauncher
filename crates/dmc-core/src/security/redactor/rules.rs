//! 按固定顺序应用结构化脱敏规则，仅在实际替换时构造输出。

use std::borrow::Cow;
use std::ops::Range;
use std::sync::LazyLock;

use aho_corasick::AhoCorasick;
use regex::{Match, Regex};

use super::{exits::redact_urls_cow, HomeMatcher, Redactor};

// 两处共享同一前缀，以保持带引号的 JSON 参数及 Unicode 大小写匹配一致。
const COMMAND_PREFIX: &str =
    r#"(?i)(?:--accessToken(?:[ \t]+|=|["'][ \t]*,[ \t]*)["']?|\bBearer[ \t]+)"#;
static PREFIX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(COMMAND_PREFIX).expect("valid command prefix regex"));
static COMMAND_TOKEN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&[COMMAND_PREFIX, r#"[^\s"',\]\}]+"#].concat()).expect("valid command token regex")
});
static WILD_TOKEN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b(?:eyJ[A-Za-z0-9_-]*\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+|sk-[A-Za-z0-9_-]+|ghp_[A-Za-z0-9]+)")
        .expect("valid wild token regex")
});
// 这些字节是对应规则的必要条件。--acce 截止于首个 s 之前，保证后缀中的
// Unicode 长 ſ 和 Kelvin 符 K 仍能交给 (?i) 正则处理。
// 代理 URL 必须含 @。只含协议和主机名的下载日志可以跳过整组正则。
const STRUCTURED_PREFIXES: [&str; 7] = ["--acce", "bearer ", "bearer\t", "eyj", "sk-", "ghp_", "@"];

/// 合并 URL、令牌、主目录的候选匹配。普通游戏日志只需扫一遍这组固定模式。
pub(super) fn structured_prefilter(home_variants: &[String]) -> AhoCorasick {
    static NO_HOME: LazyLock<AhoCorasick> = LazyLock::new(|| build_structured_prefilter(&[]));
    if home_variants.is_empty() {
        NO_HOME.clone()
    } else {
        build_structured_prefilter(home_variants)
    }
}

fn build_structured_prefilter(home_variants: &[String]) -> AhoCorasick {
    let candidates = STRUCTURED_PREFIXES
        .into_iter()
        .chain(home_variants.iter().map(String::as_str));
    AhoCorasick::builder()
        .ascii_case_insensitive(true)
        .build(candidates)
        .expect("valid structured redaction prefilter")
}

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
    let offset = if argument.starts_with("--") {
        PREFIX.find(argument)?.end()
    } else {
        // COMMAND_TOKEN 已验证 Bearer 后的分隔符。仅跳过空格和制表符以保留原字节。
        let (_, value) = argument.split_once([' ', '\t'])?;
        argument.len() - value.trim_start_matches([' ', '\t']).len()
    };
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
        if self.structured_prefilter.is_match(text.as_bytes()) {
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
        } else if !matches!(self.home, Some(HomeMatcher::Regex(_))) {
            return text;
        }
        // 带 Unicode 大小写的主目录使用独立正则。即使 ASCII 预筛未命中也必须执行。
        if let Some(matcher) = &self.home {
            let masked = match matcher {
                HomeMatcher::Aho(ac) => replace_ranges(
                    &text,
                    ac.find_iter(text.as_bytes())
                        .map(|m| (m.range(), "<USER_HOME>")),
                ),
                HomeMatcher::Regex(pattern) => pattern.replace_all(&text, "<USER_HOME>"),
            };
            if let Cow::Owned(masked) = masked {
                text = Cow::Owned(masked);
            }
        }
        text
    }
}
