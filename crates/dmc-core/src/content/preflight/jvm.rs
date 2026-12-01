//! Match the configured Java runtime to cached probes and check architecture and Rosetta.

use crate::java::{matcher::select_target_arch, plan_java_runtime, JavaMatchRequest};
use crate::mc::VersionJson;
use crate::types::{InstanceConfig, JavaMode, JavaRuntimeInfo, TargetArch};
use crate::DmcResult;

use super::types::*;

pub(super) fn runtime(
    config: &InstanceConfig,
    version: Option<&VersionJson>,
    host: &PreflightHost,
    gaps: &mut Vec<String>,
    findings: &mut Vec<PreflightFinding>,
) -> DmcResult<PreflightJava> {
    let mc = &config.game.mc_version;
    let required = version.map(VersionJson::required_java_major);
    let custom =
        config.runtime.java_mode == JavaMode::Custom && !config.runtime.java_path.trim().is_empty();
    let selected = select_probe(config, version, host, custom)?;
    let source = probe_source(selected.as_ref(), custom, gaps);
    let (arch, requires_translation) = select_target_arch(mc, host.platform);
    if let Some(java) = &selected {
        if required.is_some_and(|major| major != java.major_version) {
            runtime_finding(
                findings,
                "JAVA_MAJOR_MISMATCH",
                Severity::Error,
                "按版本清单切换 Java 主版本。",
            );
        }
        if java.arch != arch {
            runtime_finding(
                findings,
                "JAVA_ARCH_MISMATCH",
                Severity::Warning,
                "选择与本机及游戏原生库匹配的 Java 架构。",
            );
        }
    }
    if host.platform.is_apple_silicon()
        && (requires_translation
            || selected
                .as_ref()
                .is_some_and(|java| java.arch == TargetArch::X86_64))
    {
        match host.rosetta {
            Rosetta::Missing => runtime_finding(
                findings,
                "ROSETTA_MISSING",
                Severity::Error,
                "安装 Rosetta 2 后再启动。",
            ),
            Rosetta::Unknown => gaps.push("rosetta".into()),
            _ => {}
        }
    }
    Ok(PreflightJava {
        required_major: required,
        selected_major: selected.as_ref().map(|j| j.major_version),
        selected_arch: selected.as_ref().map(|j| j.arch),
        source: source.into(),
        rosetta: host.rosetta,
    })
}

fn probe_source(
    selected: Option<&JavaRuntimeInfo>,
    custom: bool,
    gaps: &mut Vec<String>,
) -> &'static str {
    match selected {
        None => {
            gaps.push("java_probe".into());
            "unverified"
        }
        Some(_) if custom => "custom_probe",
        Some(java) if java.managed_by_dmc => "managed_probe",
        Some(_) => "system_probe",
    }
}

fn select_probe(
    config: &InstanceConfig,
    version: Option<&VersionJson>,
    host: &PreflightHost,
    custom: bool,
) -> DmcResult<Option<JavaRuntimeInfo>> {
    Ok(if custom {
        std::fs::canonicalize(&config.runtime.java_path)
            .ok()
            .and_then(|path| {
                host.probed_runtimes
                    .iter()
                    .find(|java| java.path == path)
                    .cloned()
            })
    } else if let Some(required_java_major) = version.map(VersionJson::required_java_major) {
        plan_java_runtime(
            &JavaMatchRequest {
                mc_version: config.game.mc_version.clone(),
                required_java_major,
                mojang_component: version
                    .and_then(VersionJson::java_component)
                    .map(str::to_owned),
                host: host.platform,
            },
            &host.probed_runtimes,
        )?
        .existing_match
    } else {
        None
    })
}

fn runtime_finding(
    findings: &mut Vec<PreflightFinding>,
    code: &str,
    severity: Severity,
    hint: &str,
) {
    findings.push(PreflightFinding::new(
        code,
        severity,
        vec!["java".into()],
        vec![PreflightEvidence::file(
            EvidenceKind::InstanceConfig,
            "instance.toml",
        )],
        hint,
    ));
}
