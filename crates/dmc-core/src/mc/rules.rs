//! Mojang 清单 `rules` 跨平台求值器（真实 OS 版本与编译正则缓存）与安全 Maven 坐标路径转换。
//!
//! 负责判断依赖库与启动参数在当前操作系统、架构和特性开关下是否生效，并将 Maven 坐标安全
//! 映射为相对文件路径（彻底拦截路径穿越）。

use std::collections::BTreeMap;
use std::sync::{LazyLock, Mutex};

use regex::Regex;
use sysinfo::System;

use crate::error::{DmcError, DmcResult};
use crate::java::platform::{HostOs, HostPlatform};
use crate::mc::manifest::{ManifestRule, OsRuleSpec};
use crate::types::TargetArch;

// 对清单中的 `os.version` 正则做 128 条有界缓存，既避免启动时重复编译，又防止异常清单耗尽内存。
const MAX_REGEX_CACHE_ENTRIES: usize = 128;

// 宿主机系统版本号在进程生命周期内不变，启动时通过 `sysinfo` 缓存一次即可。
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

/// Mojang 清单 `rules` 数组（依赖库过滤与条件启动参数）的求值上下文。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleContext {
    /// 目标运行平台（操作系统 + CPU 架构）。
    pub platform: HostPlatform,
    /// 用于匹配 `rules[].os.version` 正则的操作系统版本号（如 Windows `10.0`）。
    pub os_version: Option<String>,
    /// 特性开关集合（如 `has_custom_resolution`、`is_quick_play_multiplayer`）。
    pub features: BTreeMap<String, bool>,
}

impl RuleContext {
    /// 按目标平台构造求值上下文：同系统取真实宿主机版本，跨平台模拟时使用主流基线版本号。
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

    /// 显式覆盖用于 `os.version` 正则匹配的操作系统版本字符串。
    pub fn with_os_version(mut self, os_version: Option<String>) -> Self {
        self.os_version = os_version;
        self
    }

    /// 注册或覆盖单个 Mojang 清单特性开关（`rules[].features`）。
    pub fn with_feature(mut self, key: impl Into<String>, enabled: bool) -> Self {
        self.features.insert(key.into(), enabled);
        self
    }

    /// 判断当前上下文是否命中单条 `OsRuleSpec`（依次校验系统名、64 位架构与版本正则）。
    pub fn matches_os(&self, os_rule: &OsRuleSpec) -> bool {
        if let Some(ref name) = os_rule.name {
            if !name.eq_ignore_ascii_case(self.platform.os.mojang_os_name()) {
                return false;
            }
        }

        if let Some(ref arch) = os_rule.arch {
            // 仅支持 64 位桌面架构；显式拒绝老旧 `x86` 32 位专用规则（如 `-Xss1M` 32 位补丁）。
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

/// 按 Mojang 官方语义求值 `rules` 数组（`allow` / `disallow`）：空数组默认放行，非空时按顺序覆盖最终结论。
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

// 严格限制 Maven 坐标分段不可含路径分隔符、盘符冒号、`..` 或控制字符，阻断路径穿越写盘。
fn is_safe_segment(seg: &str) -> bool {
    !seg.is_empty()
        && seg != "."
        && !seg.contains("..")
        && !seg
            .chars()
            .any(|c| matches!(c, '/' | '\\' | ':' | '\0') || c.is_control())
}

/// 将 Maven 坐标（`group:artifact:version[:classifier][@ext]`）安全转换为公共池相对路径。
///
/// 会逐段校验 `group` / `artifact` / `version` / `classifier` / `ext`，拒绝任何含路径分隔符
/// 或 `..` 的恶意坐标，防止第三方清单借依赖名逃逸 `<DataRoot>/pool/libraries/` 目录。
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

/// 提取 Maven 坐标的去重键 `group:artifact:classifier:ext`（忽略版本号，用于加载器库覆盖同库旧版）。
pub fn maven_coord_identity_key(coord: &str) -> Option<String> {
    let trimmed = coord.trim();
    let (main, ext) = trimmed.split_once('@').unwrap_or((trimmed, "jar"));
    let parts: Vec<&str> = main.split(':').collect();
    if parts.len() < 3 || parts.len() > 4 {
        return None;
    }
    let classifier = parts.get(3).copied().unwrap_or("");
    Some(format!("{}:{}:{classifier}:{ext}", parts[0], parts[1]))
}
