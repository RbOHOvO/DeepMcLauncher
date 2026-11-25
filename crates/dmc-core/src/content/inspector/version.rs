//! 解析模组版本与加载器区间，并求缺失依赖的共同可用区间。

use std::cmp::Ordering;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{DmcError, DmcResult};

/// 忽略构建元数据的版本比较键，支持任意位数的数字核心和预发行标识。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ParsedVersion {
    numbers: Vec<u64>,
    prerelease: Vec<Identifier>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
enum Identifier {
    Numeric(u64),
    Text(String),
}

impl ParsedVersion {
    /// 解析数字版本或可供精确匹配的非标准版本标识。
    pub fn parse(version: &str) -> Option<Self> {
        let version = version.trim();
        if version.is_empty()
            || !version
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b".-_+".contains(&byte))
        {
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
            .split('.')
            .filter(|part| !part.is_empty())
            .map(|part| {
                part.parse()
                    .map_or_else(|_| Identifier::Text(part.into()), Identifier::Numeric)
            })
            .collect();
        Some(Self::numeric(numbers, prerelease))
    }

    fn numeric(mut numbers: Vec<u64>, prerelease: Vec<Identifier>) -> Self {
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

fn numeric_core(core: &str) -> Option<Vec<u64>> {
    core.split('.').map(|part| part.parse().ok()).collect()
}

type Bound = (ParsedVersion, bool);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
struct Interval {
    lower: Option<Bound>,
    upper: Option<Bound>,
}

impl Interval {
    const ANY: Self = Self {
        lower: None,
        upper: None,
    };

    fn exact(version: ParsedVersion) -> Self {
        Self {
            lower: Some((version.clone(), true)),
            upper: Some((version, true)),
        }
    }

    fn nonempty(&self) -> bool {
        match (&self.lower, &self.upper) {
            (Some((a, li)), Some((b, ui))) => a < b || (a == b && *li && *ui),
            _ => true,
        }
    }
}

/// 版本区间的并集，区间端点记录是否包含边界。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VersionRange(Vec<Interval>);

impl VersionRange {
    /// 所有版本均满足的无约束区间。
    pub fn any() -> Self {
        Self(vec![Interval::ANY])
    }

    /// 解析 Fabric 或 Quilt 约束。空格表示交集，`||` 和 JSON 数组表示并集。
    /// JSON 对象中的 `all` 与 `any` 可组合约束。
    pub fn parse_semver(input: &str) -> DmcResult<Self> {
        let input = input.trim();
        if input.starts_with(['[', '{']) {
            let expr: Value = serde_json::from_str(input).map_err(|_| invalid_range())?;
            return Self::predicate(&expr);
        }

        let mut intervals = Vec::new();
        for clause in input.split("||") {
            let mut interval = Interval::ANY;
            for token in clause.split_whitespace() {
                let term = semver_term(token)?;
                interval = intersect_interval(&interval, &term);
            }
            if clause.trim().is_empty() && !input.is_empty() {
                return Err(invalid_range());
            }
            intervals.push(interval);
        }
        Ok(Self::union(intervals))
    }

    /// 解析 Maven 的开闭区间与并集。裸版本仅表示推荐版本，视为无硬性限制。
    pub fn parse_maven(input: &str) -> DmcResult<Self> {
        let mut remaining = input.trim();
        if !remaining.starts_with(['[', '(']) {
            if remaining.is_empty() || remaining == "*" || ParsedVersion::parse(remaining).is_some()
            {
                return Ok(Self::any());
            }
            return Err(invalid_range());
        }

        let mut intervals = Vec::new();
        loop {
            let end = remaining.find([']', ')']).ok_or_else(invalid_range)?;
            if end == 0 || !remaining.starts_with(['[', '(']) {
                return Err(invalid_range());
            }
            let interval = &remaining[1..end];
            let lower_closed = remaining.starts_with('[');
            let upper_closed = remaining.as_bytes()[end] == b']';
            intervals.push(match interval.split_once(',') {
                Some((low, high)) => Interval {
                    lower: maven_bound(low, lower_closed)?
                        .or_else(|| (!high.trim().is_empty()).then(numeric_floor)),
                    upper: maven_bound(high, upper_closed)?,
                },
                None if lower_closed && upper_closed => Interval::exact(parse_bound(interval)?),
                None => return Err(invalid_range()),
            });
            remaining = remaining[end + 1..].trim_start();
            if remaining.is_empty() {
                return Ok(Self::union(intervals));
            }
            remaining = remaining
                .strip_prefix(',')
                .ok_or_else(invalid_range)?
                .trim_start();
        }
    }

    /// 检查版本是否落入任一区间。非标准版本标识支持精确匹配。
    pub fn matches(&self, version: &str) -> bool {
        let parsed = ParsedVersion::parse(version);
        self.0.iter().any(|interval| {
            if interval == &Interval::ANY {
                return true;
            }
            let Some(version) = &parsed else { return false };
            interval.lower.as_ref().is_none_or(|(bound, inclusive)| {
                version > bound || (*inclusive && version == bound)
            }) && interval.upper.as_ref().is_none_or(|(bound, inclusive)| {
                version < bound || (*inclusive && version == bound)
            })
        })
    }

    /// 计算两组区间的非空交集。
    pub fn intersect(a: &Self, b: &Self) -> Option<Self> {
        let (a, b) = (Self::union(a.0.clone()), Self::union(b.0.clone()));
        let (mut left, mut right) = (a.0.iter().peekable(), b.0.iter().peekable());
        let mut result = Vec::new();
        while let (Some(a), Some(b)) = (left.peek(), right.peek()) {
            let intersection = intersect_interval(a, b);
            if intersection.nonempty() {
                result.push(intersection);
            }
            if upper_cmp(&a.upper, &b.upper).is_le() {
                left.next();
            } else {
                right.next();
            }
        }
        (!result.is_empty()).then_some(Self(result))
    }

    /// 计算所有约束的非空交集。没有约束时返回通配区间。
    pub fn intersect_all(ranges: &[Self]) -> Option<Self> {
        ranges.iter().try_fold(Self::any(), |current, range| {
            Self::intersect(&current, range)
        })
    }

    fn predicate(expr: &Value) -> DmcResult<Self> {
        match expr {
            Value::String(text) if !text.trim_start().starts_with(['[', '{']) => {
                Self::parse_semver(text)
            }
            Value::Array(terms) => {
                let ranges = terms
                    .iter()
                    .map(Self::predicate)
                    .collect::<DmcResult<Vec<_>>>()?;
                Ok(Self::union(
                    ranges.into_iter().flat_map(|range| range.0).collect(),
                ))
            }
            Value::Object(map) if map.len() == 1 => {
                if let Some(Value::Array(terms)) = map.get("all") {
                    let ranges = terms
                        .iter()
                        .map(Self::predicate)
                        .collect::<DmcResult<Vec<_>>>()?;
                    Ok(Self::intersect_all(&ranges).unwrap_or_else(|| Self(Vec::new())))
                } else if let Some(terms @ Value::Array(_)) = map.get("any") {
                    Self::predicate(terms)
                } else {
                    Err(invalid_range())
                }
            }
            _ => Err(invalid_range()),
        }
    }

    fn union(mut intervals: Vec<Interval>) -> Self {
        intervals.retain(Interval::nonempty);
        intervals.sort_unstable_by(|a, b| lower_cmp(&a.lower, &b.lower));
        let mut result: Vec<Interval> = Vec::new();
        for interval in intervals {
            if let Some(last) = result.last_mut().filter(|last| overlaps(last, &interval)) {
                if upper_cmp(&last.upper, &interval.upper).is_lt() {
                    last.upper = interval.upper;
                }
            } else {
                result.push(interval);
            }
        }
        Self(result)
    }
}

fn lower_cmp(a: &Option<Bound>, b: &Option<Bound>) -> Ordering {
    a.as_ref()
        .map(|(v, inclusive)| (v, !inclusive))
        .cmp(&b.as_ref().map(|(v, inclusive)| (v, !inclusive)))
}

fn upper_cmp(a: &Option<Bound>, b: &Option<Bound>) -> Ordering {
    match (a, b) {
        (Some(a), Some(b)) => a.cmp(b),
        _ => b.is_some().cmp(&a.is_some()),
    }
}

fn overlaps(a: &Interval, b: &Interval) -> bool {
    match (&a.upper, &b.lower) {
        (Some((v, vi)), Some((w, wi))) => v > w || (v == w && (*vi || *wi)),
        _ => true,
    }
}

fn intersect_interval(a: &Interval, b: &Interval) -> Interval {
    let lower = std::cmp::max_by(&a.lower, &b.lower, |a, b| lower_cmp(a, b));
    let upper = std::cmp::min_by(&a.upper, &b.upper, |a, b| upper_cmp(a, b));
    Interval {
        lower: lower.clone(),
        upper: upper.clone(),
    }
}

fn invalid_range() -> DmcError {
    DmcError::invalid_params("无法识别模组版本区间")
}

fn parse_bound(input: &str) -> DmcResult<ParsedVersion> {
    ParsedVersion::parse(input).ok_or_else(invalid_range)
}

fn maven_bound(input: &str, inclusive: bool) -> DmcResult<Option<Bound>> {
    if input.trim().is_empty() {
        Ok(None)
    } else {
        let version = parse_bound(input)?;
        if version.numbers.is_empty() {
            return Err(invalid_range());
        }
        Ok(Some((version, inclusive)))
    }
}

fn semver_term(token: &str) -> DmcResult<Interval> {
    let op = [">=", "<=", ">", "<", "=", "^", "~"]
        .into_iter()
        .find(|op| token.starts_with(op))
        .unwrap_or("");
    let text = &token[op.len()..];
    let segments: Vec<_> = text.split('.').collect();
    let wildcard = |part: &str| matches!(part, "*" | "x" | "X");
    if let Some(first) = segments.iter().position(|part| wildcard(part)) {
        if !matches!(op, "" | "=") || !segments[first..].iter().all(|part| wildcard(part)) {
            return Err(invalid_range());
        }
        if first == 0 {
            return Ok(Interval::ANY);
        }
        let prefix = numeric_core(&segments[..first].join(".")).ok_or_else(invalid_range)?;
        return compatible_interval(
            ParsedVersion::numeric(prefix.clone(), Vec::new()),
            prefix,
            first - 1,
        );
    }

    let version = parse_bound(text)?;
    if !matches!(op, "" | "=") && version.numbers.is_empty() {
        return Err(invalid_range());
    }
    Ok(match op {
        ">=" | ">" => Interval {
            lower: Some((version, op == ">=")),
            upper: None,
        },
        "<=" | "<" => Interval {
            lower: Some(numeric_floor()),
            upper: Some((version, op == "<=")),
        },
        "^" | "~" => {
            let core = text.split(['-', '+']).next().unwrap_or_default();
            let nums = numeric_core(core).ok_or_else(invalid_range)?;
            let index = if op == "~" {
                1.min(nums.len() - 1)
            } else {
                nums.iter()
                    .position(|&num| num != 0)
                    .unwrap_or(nums.len() - 1)
            };
            return compatible_interval(version, nums, index);
        }
        _ => Interval::exact(version),
    })
}

fn numeric_floor() -> Bound {
    (
        ParsedVersion::numeric(vec![0], vec![Identifier::Numeric(0)]),
        true,
    )
}

fn compatible_interval(
    version: ParsedVersion,
    mut nums: Vec<u64>,
    index: usize,
) -> DmcResult<Interval> {
    nums.truncate(index + 1);
    nums[index] = nums[index].checked_add(1).ok_or_else(invalid_range)?;
    let upper = ParsedVersion::numeric(nums, vec![Identifier::Numeric(0)]);
    Ok(Interval {
        lower: Some((version, true)),
        upper: Some((upper, false)),
    })
}
