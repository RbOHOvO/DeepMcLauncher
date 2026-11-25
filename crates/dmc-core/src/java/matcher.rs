//! 元数据驱动的 Java 版本与芯片架构动态匹配器（支持 MC 26.1 / Java 25 及 Apple Silicon Rosetta 2）。
//! Metadata-driven Java version and CPU architecture planner.

use crate::error::{DmcError, DmcResult, ErrorCode};
use crate::java::platform::{HostPlatform, RosettaStatus, ROSETTA_INSTALL_CMD};
use crate::types::{JavaInstallPlan, JavaInstallSource, JavaRuntimeInfo, TargetArch};

/// Metadata-driven Java selection request derived from the Minecraft version manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JavaMatchRequest {
    pub mc_version: String,
    /// Directly read from version manifest `javaVersion.majorVersion` (e.g. 8, 17, 21, 25, 29...).
    pub required_java_major: u32,
    /// Optional Mojang runtime component name from version manifest `javaVersion.component`.
    pub mojang_component: Option<String>,
    pub host: HostPlatform,
}

/// Parses a Minecraft release version into `(major, minor, patch)`.
///
/// Supports both classic `1.x.y` releases (e.g. `1.18.2`, `1.21.1`) and Mojang's newer
/// year-based release numbering (e.g. `26.1`, `26.1.2`).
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

/// Returns `true` if the given Minecraft version supports native ARM64 libraries on Apple Silicon.
///
/// Golden rule (ECOSYSTEM.md §3):
/// - `MC >= 1.19` (including new-era versions such as `26.1`) -> native ARM64
/// - `MC <= 1.18.2` -> x86_64 via Rosetta 2
pub fn is_apple_silicon_native_mc(mc_version: &str) -> bool {
    if let Some((major, minor, _patch)) = parse_mc_version_tuple(mc_version) {
        return major >= 2 || (major == 1 && minor >= 19);
    }

    // Snapshot format like `24w14a` or `26w03a`: 1.19 snapshots started at 22w11a.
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

    // Default to native ARM64 for unknown future version strings.
    true
}

/// Selects the target Java CPU architecture and whether Rosetta 2 is required.
pub fn select_target_arch(mc_version: &str, host: HostPlatform) -> (TargetArch, bool) {
    if host.is_apple_silicon() {
        if is_apple_silicon_native_mc(mc_version) {
            (TargetArch::Arm64, false)
        } else {
            (TargetArch::X86_64, true)
        }
    } else {
        (host.arch, false)
    }
}

/// Metadata-driven Java planner: matches an installed Java runtime or produces an install plan.
///
/// Never hardcodes Java 8/17/21 caps — honors any `required_java_major` from the version manifest
/// (including Java 25 for MC 26.1 and future releases).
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

    let existing_match = installed
        .iter()
        .filter(|rt| rt.major_version == req.required_java_major && rt.arch == target_arch)
        .max_by(|a, b| {
            a.managed_by_dmc
                .cmp(&b.managed_by_dmc)
                .then_with(|| a.full_version.cmp(&b.full_version))
        })
        .cloned();

    let (download_source, component_name) = if existing_match.is_some() {
        (None, req.mojang_component.clone())
    } else if let Some(component) = req.mojang_component.clone().filter(|c| !c.is_empty()) {
        // Primary: Mojang runtime manifest; installer transparently falls back to Adoptium if
        // Mojang does not publish that component for `(os, target_arch)`.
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

/// Verifies Rosetta 2 readiness when a `JavaInstallPlan` requires x86_64 emulation on Apple Silicon.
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
