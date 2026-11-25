//! 元数据驱动的 Java 版本与芯片架构动态匹配器（支持 `MC 26.1` / Java 25+、数字段排序与 Rosetta 2）。
//!
//! 严格遵循 INV-08：绝不硬编码 Java 8/17/21 上限，直接依据版本清单里的 `javaVersion`
//! 字段规划所需 Java，并在 Apple Silicon 上自动区分原生 ARM64 与 Rosetta 2 兜底版本。

use std::cmp::Ordering;

use crate::error::{DmcError, DmcResult, ErrorCode};
use crate::java::platform::{HostPlatform, RosettaStatus, ROSETTA_INSTALL_CMD};
use crate::types::{JavaInstallPlan, JavaInstallSource, JavaRuntimeInfo, TargetArch};

/// 从 Minecraft 版本清单提取的元数据驱动 Java 选型请求。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JavaMatchRequest {
    /// Minecraft 版本号（如 `1.18.2`、`1.21.1`、`26.1`），用于判断芯片架构兼容线。
    pub mc_version: String,
    /// 直接读取自版本清单的 `javaVersion.majorVersion`（如 `8`、`17`、`21`、`25`、`29` 等）。
    pub required_java_major: u32,
    /// 可选的 Mojang 运行时组件名（来自版本清单 `javaVersion.component`）。
    pub mojang_component: Option<String>,
    /// 当前宿主机系统与 CPU 架构。
    pub host: HostPlatform,
}

/// 将 Minecraft 正式版本号解析为 `(major, minor, patch)` 三元组。
///
/// 同时兼容经典 `1.x.y`（如 `1.18.2`、`1.21.1`）与 Mojang 新年份编号（如 `26.1`、`26.1.2`）。
pub fn parse_mc_version_tuple(mc_version: &str) -> Option<(u32, u32, u32)> {
    let base = mc_version
        .trim()
        .split(['-', ' '])
        .next()
        .unwrap_or_default();
    let mut parts = base.split('.');
    let major = parts.next()?.parse::<u32>().ok()?;
    let minor = parts.next()?.parse::<u32>().ok()?;
    let patch = parts
        .next()
        .and_then(|p| p.parse::<u32>().ok())
        .unwrap_or(0);
    Some((major, minor, patch))
}

/// 按数字分段语义比较两个 Java 版本字符串，避免字典序误判（如 `"21.0.9" > "21.0.10"`）。
///
/// 排序规则：`21.0.10 > 21.0.9`、`1.8.0_412 > 1.8.0_92`，同数字核心时正式版（`25`）优于预览版（`25-ea`）。
pub fn compare_java_version_strings(a: &str, b: &str) -> Ordering {
    fn split_version(raw: &str) -> (Vec<u64>, bool, Vec<u64>) {
        let trimmed = raw.trim().trim_matches('"');
        let (core_and_pre, build_part) = trimmed.split_once('+').unwrap_or((trimmed, ""));
        let (core, pre) = core_and_pre
            .split_once('-')
            .map_or((core_and_pre, None), |(c, p)| (c, Some(p)));
        let nums: Vec<u64> = core
            .split(|c: char| !c.is_ascii_digit())
            .filter(|s| !s.is_empty())
            .filter_map(|s| s.parse::<u64>().ok())
            .collect();
        let build_nums: Vec<u64> = build_part
            .split(|c: char| !c.is_ascii_digit())
            .filter(|s| !s.is_empty())
            .filter_map(|s| s.parse::<u64>().ok())
            .collect();
        (nums, pre.is_some(), build_nums)
    }

    let (nums_a, pre_a, build_a) = split_version(a);
    let (nums_b, pre_b, build_b) = split_version(b);
    let max_len = nums_a.len().max(nums_b.len());
    for i in 0..max_len {
        let seg_a = nums_a.get(i).copied().unwrap_or(0);
        let seg_b = nums_b.get(i).copied().unwrap_or(0);
        match seg_a.cmp(&seg_b) {
            Ordering::Equal => {}
            ord => return ord,
        }
    }

    // 同一数字核心下，无预发布后缀的 GA 正式版应优先于 `-ea` / `-beta` 预览构建。
    match (!pre_a).cmp(&(!pre_b)) {
        Ordering::Equal => {}
        ord => return ord,
    }

    match build_a.cmp(&build_b) {
        Ordering::Equal => a.cmp(b),
        ord => ord,
    }
}

/// 判断给定 Minecraft 版本在 Apple Silicon 上是否支持原生 ARM64 LWJGL 运行库。
///
/// 跨平台黄金规则（`ECOSYSTEM.md` §3）：
/// - `MC >= 1.19`（含 `26.1` 等新年份主版本号）官方提供 ARM64 原生库，走原生 `Arm64`；
/// - `MC <= 1.18.2` 缺少官方 ARM64 LWJGL 原生库，必须使用 `x86_64` Java 经 Rosetta 2 转译运行。
pub fn is_apple_silicon_native_mc(mc_version: &str) -> bool {
    if let Some((major, minor, _patch)) = parse_mc_version_tuple(mc_version) {
        // `major >= 2` 覆盖 Mojang 新年份正式版本（如 `26.1` -> `(26, 1, 0)`）。
        return major >= 2 || (major == 1 && minor >= 19);
    }

    // 快照版本（如 `24w14a`、`26w03a`）：MC 1.19 周期自 `22w11a` 起引入 Apple Silicon 原生支持。
    let lower = mc_version.trim().to_ascii_lowercase();
    if let Some((yy_str, rest)) = lower.split_once('w') {
        if let (Ok(yy), Some(ww_str)) = (
            yy_str.parse::<u32>(),
            rest.get(0..2)
                .filter(|s| s.chars().all(|c| c.is_ascii_digit())),
        ) {
            if let Ok(ww) = ww_str.parse::<u32>() {
                return yy > 22 || (yy == 22 && ww >= 11);
            }
        }
    }

    // 无法识别的未来新命名版本默认按原生 ARM64 处理，避免误走转译。
    true
}

/// 根据 Minecraft 版本与宿主机架构决定目标 Java 架构，以及是否依赖 Rosetta 2。
pub fn select_target_arch(mc_version: &str, host: HostPlatform) -> (TargetArch, bool) {
    if host.is_apple_silicon() {
        // Apple Silicon 上 `>= 1.19` 走原生 ARM64 满血性能；`<= 1.18.2` 切 x86_64 + Rosetta 2 防 LWJGL 崩溃。
        if is_apple_silicon_native_mc(mc_version) {
            (TargetArch::Arm64, false)
        } else {
            (TargetArch::X86_64, true)
        }
    } else {
        (host.arch, false)
    }
}

/// 元数据驱动的 Java 运行时规划器：优先复用已装匹配运行时，否则生成下载安装计划。
///
/// 严格按清单提供的 `required_java_major`（含 `MC 26.1` 所需 Java 25 及未来更高版本）动态匹配，
/// 不写死版本上限；有多个可用项时优先选 DMC 托管池内更新的小版本。
pub fn plan_java_runtime(
    req: &JavaMatchRequest,
    installed: &[JavaRuntimeInfo],
) -> DmcResult<JavaInstallPlan> {
    if req.required_java_major == 0 {
        return Err(DmcError::invalid_params(
            "required_java_major from version manifest must be >= 1",
        ));
    }

    let (target_arch, requires_rosetta) = select_target_arch(&req.mc_version, req.host);

    // 优先复用 DMC 公共池受管版本，其次按数字语义选最新补丁版本，避免旧补丁安全缺陷。
    let existing_match = installed
        .iter()
        .filter(|rt| rt.major_version == req.required_java_major && rt.arch == target_arch)
        .max_by(|a, b| {
            a.managed_by_dmc
                .cmp(&b.managed_by_dmc)
                .then_with(|| compare_java_version_strings(&a.full_version, &b.full_version))
        })
        .cloned();

    // 版本清单声明了 Mojang 组件名时优先走官方组件源，否则自动回退到 Adoptium Temurin 动态版本源。
    let (download_source, component_name) = if existing_match.is_some() {
        (None, req.mojang_component.clone())
    } else if let Some(component) = req.mojang_component.clone().filter(|c| !c.is_empty()) {
        (Some(JavaInstallSource::MojangRuntime), Some(component))
    } else {
        (
            Some(JavaInstallSource::AdoptiumTemurin),
            Some(format!("temurin-{}", req.required_java_major)),
        )
    };

    Ok(JavaInstallPlan {
        required_major: req.required_java_major,
        target_arch,
        requires_rosetta,
        existing_match,
        download_source,
        component_name,
    })
}

/// 当安装/启动计划依赖 Rosetta 2 转译时，校验宿主机是否已安装；未安装则返回带命令提示的明确错误。
pub fn ensure_rosetta_ready(plan: &JavaInstallPlan, status: &RosettaStatus) -> DmcResult<()> {
    if !plan.requires_rosetta {
        return Ok(());
    }

    match status {
        RosettaStatus::Installed | RosettaStatus::NotApplicable => Ok(()),
        RosettaStatus::Missing { install_command } => {
            let cmd = if install_command.is_empty() {
                ROSETTA_INSTALL_CMD
            } else {
                install_command.as_str()
            };
            Err(DmcError::new(
                ErrorCode::NotFound,
                "Apple Silicon 运行 Minecraft 1.18.2 及以下版本需要 Rosetta 2（当前未检测到）。",
            )
            .with_hint(format!("请在终端执行 `{cmd}` 安装 Rosetta 2 后重试。")))
        }
    }
}
