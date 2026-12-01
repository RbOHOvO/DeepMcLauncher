//! 解析并比较模组语义与 Maven 版本号（支持数字核心与数字/字母预发行分段）。

use std::cmp::Ordering;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// 忽略构建元数据的版本比较键，支持任意位数的数字核心和预发行标识。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ParsedVersion {
    pub(super) numbers: Vec<u64>,
    pub(super) prerelease: Vec<Identifier>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub(super) enum Identifier {
    Numeric(u64),
    Text(String),
}

impl ParsedVersion {
    /// 解析数字版本或可供精确匹配的非标准版本标识。
    pub fn parse(version: &str) -> Option<Self> {
        let version = version.trim();
        let valid = !version.is_empty()
            && version
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-_+".contains(&b));
        if !valid {
            return None;
        }
        let (version, _) = version.split_once('+').unwrap_or((version, ""));
        let (core, pre) = version.split_once('-').unwrap_or((version, ""));
        let Some(numbers) = numeric_core(core) else {
            return Some(Self {
                numbers: Vec::new(),
                prerelease: vec![Identifier::Text(version.into())],
            });
        };
        let prerelease = pre
            .split(['.', '-'])
            .filter(|part| !part.is_empty())
            .flat_map(split_alnum_identifiers)
            .collect();
        Some(Self::numeric(numbers, prerelease))
    }

    pub(super) fn numeric(mut numbers: Vec<u64>, prerelease: Vec<Identifier>) -> Self {
        while numbers.len() > 1 && numbers.last() == Some(&0) {
            numbers.pop();
        }
        Self {
            numbers,
            prerelease,
        }
    }
}

impl Ord for ParsedVersion {
    fn cmp(&self, other: &Self) -> Ordering {
        self.numbers.cmp(&other.numbers).then_with(|| {
            self.prerelease
                .is_empty()
                .cmp(&other.prerelease.is_empty())
                .then_with(|| self.prerelease.cmp(&other.prerelease))
        })
    }
}

impl PartialOrd for ParsedVersion {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

pub(super) fn numeric_core(core: &str) -> Option<Vec<u64>> {
    core.split('.').map(|part| part.parse().ok()).collect()
}

fn split_alnum_identifiers(part: &str) -> Vec<Identifier> {
    let bytes = part.as_bytes();
    let (mut out, mut i) = (Vec::new(), 0);
    while i < bytes.len() {
        let is_digit = bytes[i].is_ascii_digit();
        let start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() == is_digit {
            i += 1;
        }
        let seg = &part[start..i];
        out.push(if is_digit {
            seg.parse()
                .map_or_else(|_| Identifier::Text(seg.into()), Identifier::Numeric)
        } else {
            Identifier::Text(seg.into())
        });
    }
    out
}
