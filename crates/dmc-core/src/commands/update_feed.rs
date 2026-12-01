//! 更新源 JSON 解析（自定义云端 `/releases/latest.json` 与 GitHub Releases）、平台安装包匹配与 SemVer 2.0.0 比较。

use std::cmp::Ordering;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::error::{DmcError, DmcResult};
use crate::types::config::validate_update_feed_url;

/// 启动器更新检查的结构化响应载荷。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub(crate) struct UpdateCheckResult {
    pub(crate) current_version: String,
    pub(crate) latest_version: String,
    pub(crate) update_available: bool,
    pub(crate) published_at: Option<String>,
    pub(crate) changelog: Option<String>,
    pub(crate) download_url: Option<String>,
    pub(crate) sha256: Option<String>,
    pub(crate) release_page_url: Option<String>,
    pub(crate) deferred_by_running_game: bool,
    pub(crate) source: String,
}

/// 解析自定义云端 `/releases/latest.json` 或 GitHub Release JSON 并执行 SemVer 比较。
pub(crate) fn parse_update_feed(
    body: &[u8],
    current_version: &str,
    platform: &str,
    arch: &str,
    deferred_by_running_game: bool,
) -> DmcResult<UpdateCheckResult> {
    let doc: Value = serde_json::from_slice(body)
        .map_err(|_| DmcError::invalid_params("更新源返回的内容不是合法 JSON。"))?;
    let obj = doc
        .as_object()
        .ok_or_else(|| DmcError::invalid_params("更新源 JSON 顶层必须是对象。"))?;

    if let Some(ver) = non_empty(obj.get("version")) {
        return Ok(parse_custom(
            obj,
            &ver,
            current_version,
            platform,
            arch,
            deferred_by_running_game,
        ));
    }
    if let Some(tag) = non_empty(obj.get("tag_name")) {
        return Ok(parse_github(
            obj,
            &tag,
            current_version,
            platform,
            arch,
            deferred_by_running_game,
        ));
    }
    Err(DmcError::invalid_params(
        "更新源 JSON 缺少 version 或 tag_name 字段。",
    ))
}

fn parse_custom(
    obj: &Map<String, Value>,
    raw_ver: &str,
    current_version: &str,
    platform: &str,
    arch: &str,
    deferred_by_running_game: bool,
) -> UpdateCheckResult {
    let latest = strip_v(raw_ver).to_owned();
    let matched = obj.get("assets").and_then(Value::as_array).and_then(|arr| {
        arr.iter()
            .filter_map(|asset| {
                let p = asset.get("platform").and_then(Value::as_str).unwrap_or("");
                if norm_platform(p) != Some(platform) {
                    return None;
                }
                let a = asset
                    .get("arch")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim();
                let score = if norm_arch(a) == Some(arch) {
                    3u8
                } else if a.eq_ignore_ascii_case("universal") {
                    2
                } else if a.is_empty() {
                    1
                } else {
                    0
                };
                (score > 0).then_some((score, asset))
            })
            .max_by_key(|(score, _)| *score)
            .map(|(_, asset)| asset)
    });
    let download_url = matched
        .and_then(|a| non_empty(a.get("url")))
        .filter(|u| validate_update_feed_url(u).is_ok());
    let sha256 = matched
        .and_then(|a| non_empty(a.get("sha256")))
        .map(|s| s.to_ascii_lowercase());
    UpdateCheckResult {
        current_version: strip_v(current_version.trim()).to_owned(),
        update_available: compare_semver(&latest, current_version) == Some(Ordering::Greater),
        latest_version: latest,
        published_at: non_empty(obj.get("published_at")),
        changelog: non_empty(obj.get("changelog")).or_else(|| non_empty(obj.get("notes"))),
        download_url,
        sha256,
        release_page_url: non_empty(obj.get("release_page_url"))
            .or_else(|| non_empty(obj.get("html_url")))
            .filter(|u| validate_update_feed_url(u).is_ok()),
        deferred_by_running_game,
        source: "custom_feed".to_owned(),
    }
}

fn parse_github(
    obj: &Map<String, Value>,
    raw_tag: &str,
    current_version: &str,
    platform: &str,
    arch: &str,
    deferred_by_running_game: bool,
) -> UpdateCheckResult {
    let latest = strip_v(raw_tag).to_owned();
    let best = obj
        .get("assets")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|asset| {
            let name = asset.get("name")?.as_str()?;
            let url = non_empty(asset.get("browser_download_url"))
                .filter(|u| validate_update_feed_url(u).is_ok())?;
            let score = score_github_asset(name, platform, arch);
            (score > 0).then(|| {
                let sha = non_empty(asset.get("digest"))
                    .and_then(|d| d.strip_prefix("sha256:").map(|s| s.to_ascii_lowercase()));
                (score, url, sha)
            })
        })
        .max_by_key(|(score, _, _)| *score);
    let (download_url, sha256) = best.map_or((None, None), |(_, u, h)| (Some(u), h));
    UpdateCheckResult {
        current_version: strip_v(current_version.trim()).to_owned(),
        update_available: compare_semver(&latest, current_version) == Some(Ordering::Greater),
        latest_version: latest,
        published_at: non_empty(obj.get("published_at")),
        changelog: non_empty(obj.get("body")),
        download_url,
        sha256,
        release_page_url: non_empty(obj.get("html_url"))
            .filter(|u| validate_update_feed_url(u).is_ok()),
        deferred_by_running_game,
        source: "github_releases".to_owned(),
    }
}

fn score_github_asset(name: &str, platform: &str, arch: &str) -> u32 {
    let lower = name.to_ascii_lowercase();
    const IGNORED_EXTS: &[&str] = &[
        ".sig",
        ".sha256",
        ".txt",
        ".asc",
        ".blockmap",
        ".json",
        ".yml",
        ".yaml",
    ];
    if IGNORED_EXTS.iter().any(|ext| lower.ends_with(ext)) {
        return 0;
    }
    let os_score = match platform {
        "macos" if lower.ends_with(".dmg") => 30,
        "macos"
            if lower.ends_with(".app.tar.gz")
                || lower.contains("macos")
                || lower.contains("darwin") =>
        {
            20
        }
        "windows" if lower.ends_with(".msi") || lower.ends_with(".exe") => 30,
        "windows" if lower.contains("windows") || lower.contains("win64") => 20,
        "linux" if lower.ends_with(".appimage") => 30,
        "linux"
            if lower.ends_with(".deb") || lower.ends_with(".rpm") || lower.contains("linux") =>
        {
            20
        }
        _ => 0,
    };
    if os_score == 0 {
        return 0;
    }
    let has_arm64 = lower.contains("aarch64") || lower.contains("arm64");
    let has_x64 = lower.contains("x86_64") || lower.contains("x64") || lower.contains("amd64");
    let arch_score = match arch {
        "aarch64" if has_arm64 => 10,
        "x86_64" if has_x64 => 10,
        _ if lower.contains("universal") => 5,
        "aarch64" if has_x64 => return 0,
        "x86_64" if has_arm64 => return 0,
        _ => 1,
    };
    os_score + arch_score
}

struct ParsedSemVer<'a> {
    core: (u64, u64, u64),
    pre: Option<&'a str>,
}

/// 按 SemVer 2.0.0 规则比较两个版本号字符串（支持可选 `v` 前缀、预发布标签与构建元数据）。
pub(crate) fn compare_semver(left: &str, right: &str) -> Option<Ordering> {
    let (l, r) = (parse_semver(left)?, parse_semver(right)?);
    Some(match l.core.cmp(&r.core) {
        Ordering::Equal => match (l.pre, r.pre) {
            (None, None) => Ordering::Equal,
            (None, Some(_)) => Ordering::Greater,
            (Some(_), None) => Ordering::Less,
            (Some(a), Some(b)) => compare_prerelease(a, b),
        },
        other => other,
    })
}

fn parse_semver(raw: &str) -> Option<ParsedSemVer<'_>> {
    let stripped = strip_v(raw.trim());
    let base = match stripped.split_once('+') {
        Some((_, "")) => return None,
        Some((before, _)) => before,
        None => stripped,
    };
    let (core, pre) = match base.split_once('-') {
        Some((c, p)) => {
            if p.is_empty()
                || p.split('.').any(|seg| {
                    seg.is_empty() || !seg.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                })
            {
                return None;
            }
            (c, Some(p))
        }
        None => (base, None),
    };
    let mut parts = core.split('.');
    let major = parse_ascii_u64(parts.next()?)?;
    let minor = parse_ascii_u64(parts.next().unwrap_or("0"))?;
    let patch = parse_ascii_u64(parts.next().unwrap_or("0"))?;
    parts.next().is_none().then_some(ParsedSemVer {
        core: (major, minor, patch),
        pre,
    })
}

fn parse_ascii_u64(segment: &str) -> Option<u64> {
    (!segment.is_empty() && segment.bytes().all(|b| b.is_ascii_digit()))
        .then(|| segment.parse().ok())
        .flatten()
}

fn compare_prerelease(left: &str, right: &str) -> Ordering {
    let (mut li, mut ri) = (left.split('.'), right.split('.'));
    loop {
        match (li.next(), ri.next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(a), Some(b)) => {
                let ord = match (parse_ascii_u64(a), parse_ascii_u64(b)) {
                    (Some(na), Some(nb)) => na.cmp(&nb),
                    (Some(_), None) => Ordering::Less,
                    (None, Some(_)) => Ordering::Greater,
                    (None, None) => a.cmp(b),
                };
                if ord != Ordering::Equal {
                    return ord;
                }
            }
        }
    }
}

fn strip_v(raw: &str) -> &str {
    raw.strip_prefix(['v', 'V']).unwrap_or(raw)
}

fn norm_platform(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "macos" | "darwin" | "osx" => Some("macos"),
        "windows" | "win" | "win32" | "win64" => Some("windows"),
        "linux" => Some("linux"),
        _ => None,
    }
}

fn norm_arch(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "aarch64" | "arm64" => Some("aarch64"),
        "x86_64" | "amd64" | "x64" => Some("x86_64"),
        _ => None,
    }
}

fn non_empty(val: Option<&Value>) -> Option<String> {
    val.and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}
