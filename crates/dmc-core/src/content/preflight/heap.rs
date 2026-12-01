//! Evaluate effective JVM heap and collector flags with their configuration evidence.

use std::collections::{BTreeMap, BTreeSet};

use crate::mc::launcher::jvm_options::{compose_jvm_options, launch_rules};
use crate::mc::{supports_modern_quick_play, VersionJson};
use crate::types::{InstanceConfig, LoaderProfilePatch};

use super::types::*;

const MIB: u64 = 1024 * 1024;
const COLLECTORS: &[&str] = &[
    "UseSerialGC",
    "UseParallelGC",
    "UseG1GC",
    "UseZGC",
    "UseShenandoahGC",
    "UseEpsilonGC",
    "UseConcMarkSweepGC",
];

pub(super) fn heap(
    config: &InstanceConfig,
    version: Option<&VersionJson>,
    patch: Option<&LoaderProfilePatch>,
    global: u32,
    host: &PreflightHost,
    findings: &mut Vec<PreflightFinding>,
) -> PreflightHeap {
    let (args, has_manifest_args) = launch_arguments(config, version, patch, global, host);
    let effective = HeapOptions::parse(&args);
    let mut gaps = coverage_gaps(config, version, patch, host, &args);
    if effective.dynamic_min || effective.dynamic_max {
        gaps.push("unresolved_heap_template".into());
    }
    let evidence = option_evidence(config, version, patch, has_manifest_args);
    effective.diagnose(host.physical_mib, &evidence, findings);
    PreflightHeap {
        xms_mib: effective.min.map(|b| b.div_ceil(MIB)),
        xmx_mib: effective.max.map(|b| b.div_ceil(MIB)),
        host_mib: host.physical_mib,
        active_collectors: effective.collectors.into_iter().collect(),
        coverage: gaps,
    }
}

fn launch_arguments(
    config: &InstanceConfig,
    version: Option<&VersionJson>,
    patch: Option<&LoaderProfilePatch>,
    global: u32,
    host: &PreflightHost,
) -> (Vec<String>, bool) {
    let runtime = &config.runtime;
    let ctx = launch_rules(
        runtime,
        host.platform,
        false,
        !runtime.quick_play_server.trim().is_empty()
            && supports_modern_quick_play(&config.game.mc_version),
    );
    let (width, height) = (
        runtime.window_width.to_string(),
        runtime.window_height.to_string(),
    );
    let vars = BTreeMap::from([
        ("${resolution_width}", width.as_str()),
        ("${resolution_height}", height.as_str()),
        ("${version_name}", config.game.mc_version.as_str()),
        ("${launcher_name}", "DeepMinecraft"),
        ("${launcher_version}", env!("CARGO_PKG_VERSION")),
    ]);
    let manifest = version
        .map(|v| v.resolved_jvm_args(&ctx))
        .unwrap_or_default();
    // Built-in auth providers only contribute agent options. Preflight never requests tokens.
    let args = compose_jvm_options(
        runtime,
        Some(global),
        host.physical_mib,
        &manifest,
        patch,
        &[],
        &vars,
    );
    (args, !manifest.is_empty())
}

fn coverage_gaps(
    config: &InstanceConfig,
    version: Option<&VersionJson>,
    patch: Option<&LoaderProfilePatch>,
    host: &PreflightHost,
    args: &[String],
) -> Vec<String> {
    let mut gaps = Vec::new();
    if version.is_none() {
        gaps.push("version_manifest".into());
    }
    if config.game.loader != crate::LoaderKind::Vanilla && patch.is_none() {
        gaps.push("loader_patch".into());
    }
    if args.iter().any(|a| a.starts_with('@')) {
        gaps.push("java_argfile".into());
    }
    if host.inherited_java_options {
        gaps.push("inherited_java_options".into());
    }
    if host.physical_mib.is_none() {
        gaps.push("physical_memory".into());
    }
    gaps
}

fn option_evidence(
    config: &InstanceConfig,
    version: Option<&VersionJson>,
    patch: Option<&LoaderProfilePatch>,
    has_manifest_args: bool,
) -> Vec<PreflightEvidence> {
    let mut evidence = vec![PreflightEvidence::file(
        EvidenceKind::InstanceConfig,
        "instance.toml",
    )];
    if let Some(version) = version.filter(|_| has_manifest_args) {
        evidence.push(PreflightEvidence::file(
            EvidenceKind::VersionManifest,
            format!("pool/versions/{0}/{0}.json", version.id),
        ));
    }
    if let Some(p) = patch.filter(|p| !p.extra_jvm_args.is_empty()) {
        evidence.push(PreflightEvidence::file(
            EvidenceKind::LoaderPatch,
            format!(
                "pool/loaders/{}/{}/{}.patch.json",
                p.loader, config.game.mc_version, p.loader_version
            ),
        ));
    }
    evidence
}

#[derive(Default)]
struct HeapOptions {
    min: Option<u64>,
    max: Option<u64>,
    dynamic_min: bool,
    dynamic_max: bool,
    collectors: BTreeSet<String>,
}

impl HeapOptions {
    fn parse(args: &[String]) -> Self {
        let mut heap = Self::default();
        // Later launch options override earlier sizes and can disable a previously enabled GC.
        for option in args {
            if let Some(value) = option.strip_prefix("-Xms") {
                heap.dynamic_min = value.contains("${");
                heap.min = bytes(value);
            }
            if let Some(value) = option.strip_prefix("-Xmx") {
                heap.dynamic_max = value.contains("${");
                heap.max = bytes(value);
            }
            if let Some(flag) = option
                .strip_prefix("-XX:+")
                .filter(|flag| COLLECTORS.contains(flag))
            {
                heap.collectors.insert(flag.to_owned());
            }
            if let Some(flag) = option.strip_prefix("-XX:-") {
                heap.collectors.remove(flag);
            }
        }
        heap
    }

    fn diagnose(
        &self,
        host_mib: Option<u64>,
        evidence: &[PreflightEvidence],
        findings: &mut Vec<PreflightFinding>,
    ) {
        let mut finding = |code, subject: &str, severity, hint| {
            findings.push(PreflightFinding::new(
                code,
                severity,
                vec![subject.into()],
                evidence.to_vec(),
                hint,
            ))
        };
        if (self.min.is_none() && !self.dynamic_min)
            || (self.max.is_none() && !self.dynamic_max)
            || self.min.zip(self.max).is_some_and(|(min, max)| min > max)
        {
            finding(
                "HEAP_SIZE_INVALID",
                "heap",
                Severity::Error,
                "检查堆大小的单位，并使初始堆不超过最大堆。",
            );
        }
        if let Some((max, host)) = self.max.zip(host_mib) {
            let total = u128::from(host) * u128::from(MIB);
            let max = u128::from(max);
            if max > total {
                finding(
                    "HEAP_EXCEEDS_HOST",
                    "heap",
                    Severity::Error,
                    "将最大堆调至本机物理内存以内。",
                );
            } else if (total - max) * 100 < (2048 * u128::from(MIB) * 100).max(total * 15) {
                finding(
                    "HEAP_LOW_HEADROOM",
                    "heap",
                    Severity::Advisory,
                    "调低最大堆，为系统及原生库预留内存。",
                );
            }
        }
        if self.collectors.len() > 1 {
            finding(
                "GC_COLLECTOR_CONFLICT",
                "gc",
                Severity::Error,
                "保留一种垃圾收集器并移除冲突的 JVM 参数。",
            );
        }
    }
}

fn bytes(raw: &str) -> Option<u64> {
    let (number, multiplier) = match raw.as_bytes().last()?.to_ascii_lowercase() {
        b'k' => (&raw[..raw.len() - 1], 1024),
        b'm' => (&raw[..raw.len() - 1], MIB),
        b'g' => (&raw[..raw.len() - 1], 1024 * MIB),
        b't' => (&raw[..raw.len() - 1], MIB * MIB),
        _ => (raw, 1),
    };
    if !number.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    number
        .parse::<u64>()
        .ok()?
        .checked_mul(multiplier)
        .filter(|b| *b > 0)
}
