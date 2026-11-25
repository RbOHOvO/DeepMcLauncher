//! Mojang 清单 `rules` 跨平台求值器（真实 OS 版本与编译正则缓存）与安全 Maven 坐标路径转换。
//! Mojang manifest `rules` evaluator (cached regex + host OS version) and safe Maven path mapper.

use std::collections::BTreeMap;
use std::sync::{LazyLock, Mutex};

use regex::Regex;
use sysinfo::System;

use crate::error::{DmcError, DmcResult};
use crate::java::platform::{HostOs, HostPlatform};
use crate::mc::manifest::{ManifestRule, OsRuleSpec};
use crate::types::TargetArch;

const MAX_REGEX_CACHE_ENTRIES: usize = 128;

static HOST_OS_VERSION: LazyLock<Option<String>> = LazyLock::new(System::os_version);

static OS_VERSION_REGEX_CACHE: LazyLock<Mutex<BTreeMap<String, Option<Regex>>>> =
    LazyLock::new(|| Mutex::new(BTreeMap::new()));

fn cached_version_regex_matches(pattern: &str, text: &str) -> bool {
    let mut guard = OS_VERSION_REGEX_CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(cached) = guard.get(pattern) {
        return cached.as_ref().is_some_and(|re| re.is_match(text));
    }
    if guard.len() >= MAX_REGEX_CACHE_ENTRIES {
        guard.clear();
    }
    let compiled = Regex::new(pattern).ok();
    let matched = compiled.as_ref().is_some_and(|re| re.is_match(text));
    guard.insert(pattern.to_string(), compiled);
    matched
}

/// Evaluation context for Mojang `rules` arrays on libraries and launch arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleContext {
    pub platform: HostPlatform,
    pub os_version: Option<String>,
    pub features: BTreeMap<String, bool>,
}

impl RuleContext {
    pub fn for_platform(platform: HostPlatform) -> Self {
        let os_version = if platform.os == HostOs::current() {
            HOST_OS_VERSION.clone()
        } else {
            match platform.os {
                HostOs::Windows => Some("10.0".to_string()),
                HostOs::MacOs => Some("14.0".to_string()),
                HostOs::Linux => Some("6.0".to_string()),
            }
        };
        Self {
            platform,
            os_version,
            features: BTreeMap::new(),
        }
    }

    pub fn with_os_version(mut self, os_version: Option<String>) -> Self {
        self.os_version = os_version;
        self
    }

    pub fn with_feature(mut self, key: impl Into<String>, enabled: bool) -> Self {
        self.features.insert(key.into(), enabled);
        self
    }

    pub fn matches_os(&self, os_rule: &OsRuleSpec) -> bool {
        if let Some(ref name) = os_rule.name {
            if !name.eq_ignore_ascii_case(self.platform.os.mojang_os_name()) {
                return false;
            }
        }

        if let Some(ref arch) = os_rule.arch {
            let matches_arch = match arch.to_ascii_lowercase().as_str() {
                "arm64" | "aarch64" => self.platform.arch == TargetArch::Arm64,
                "x86_64" | "x64" | "amd64" => self.platform.arch == TargetArch::X86_64,
                "x86" => false,
                _ => false,
            };
            if !matches_arch {
                return false;
            }
        }

        if let Some(ref ver_pattern) = os_rule.version {
            let Some(ref actual_ver) = self.os_version else {
                return false;
            };
            if !cached_version_regex_matches(ver_pattern, actual_ver) {
                return false;
            }
        }

        true
    }
}

/// Evaluates Mojang rule arrays (`allow` / `disallow`). Empty rules default to allowed.
pub fn evaluate_rules(rules: &[ManifestRule], ctx: &RuleContext) -> bool {
    if rules.is_empty() {
        return true;
    }

    let mut allowed = false;
    for rule in rules {
        let os_ok = rule.os.as_ref().is_none_or(|os| ctx.matches_os(os));
        let features_ok = rule
            .features
            .iter()
            .all(|(k, expected)| ctx.features.get(k).copied().unwrap_or(false) == *expected);

        if os_ok && features_ok {
            allowed = rule.action.eq_ignore_ascii_case("allow");
        }
    }
    allowed
}

fn is_safe_segment(seg: &str) -> bool {
    !seg.is_empty()
        && seg != "."
        && !seg.contains("..")
        && !seg
            .chars()
            .any(|c| matches!(c, '/' | '\\' | ':' | '\0') || c.is_control())
}

/// Converts a Maven coordinate (`group:artifact:version[:classifier][@ext]`) to a validated
/// relative pool path, rejecting path separators or `..` traversal segments.
pub fn maven_coord_to_rel_path(coord: &str) -> DmcResult<String> {
    let trimmed = coord.trim();
    let (main, ext) = match trimmed.split_once('@') {
        Some((m, e)) => {
            if !is_safe_segment(e) {
                return Err(DmcError::invalid_params(format!(
                    "unsafe Maven extension in coordinate: {coord}"
                )));
            }
            (m, e)
        }
        None => (trimmed, "jar"),
    };

    let parts: Vec<&str> = main.split(':').collect();
    if parts.len() < 3 || parts.len() > 4 {
        return Err(DmcError::invalid_params(format!(
            "invalid Maven coordinate: {coord}"
        )));
    }

    let group = parts[0];
    if group.is_empty() || !group.split('.').all(is_safe_segment) {
        return Err(DmcError::invalid_params(format!(
            "unsafe Maven group in coordinate: {coord}"
        )));
    }

    let artifact = parts[1];
    let version = parts[2];
    if !is_safe_segment(artifact) || !is_safe_segment(version) {
        return Err(DmcError::invalid_params(format!(
            "unsafe Maven artifact/version in coordinate: {coord}"
        )));
    }

    let filename = if parts.len() == 4 {
        let classifier = parts[3];
        if !is_safe_segment(classifier) {
            return Err(DmcError::invalid_params(format!(
                "unsafe Maven classifier in coordinate: {coord}"
            )));
        }
        format!("{artifact}-{version}-{classifier}.{ext}")
    } else {
        format!("{artifact}-{version}.{ext}")
    };

    let group_path = group.replace('.', "/");
    Ok(format!("{group_path}/{artifact}/{version}/{filename}"))
}
