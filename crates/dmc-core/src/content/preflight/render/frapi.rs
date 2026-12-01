//! Diagnose Fabric Rendering API bridge compatibility from declarations and log evidence.

use super::{evidence, Inventory};
use crate::content::crash::LogDiagnosticGroup;
use crate::content::inspector::{InspectionAnomaly, InspectionReport};
use crate::content::preflight::types::*;

pub(super) fn check(
    map: &Inventory<'_>,
    report: &InspectionReport,
    logs: &[LogDiagnosticGroup],
    findings: &mut Vec<PreflightFinding>,
) {
    let known = |id: &str| {
        map.get(id)
            .and_then(|v| v.iter().find(|p| p.confidence == Confidence::Confirmed))
    };
    let sodium = known("sodium");
    let bridge = known("indium");
    let embeddium = known("embeddium");
    let family = sodium.and_then(|p| p.version).and_then(release_family);
    let incompatible = report.anomalies.iter().any(bridge_conflict);
    let integrated = embeddium.is_some() || family.is_some_and(|v| v >= (0, 6));
    if let Some(indium) = bridge.filter(|_| integrated || incompatible) {
        let mut refs = vec![indium.location()];
        if let Some(renderer) = embeddium.or(sodium) {
            refs.push(renderer.location());
        }
        findings.push(PreflightFinding::new(
            "INDIUM_STALE",
            Severity::Warning,
            vec!["indium".into()],
            refs,
            "核对 Indium 的渲染器版本约束，移除多余桥接或使用匹配版本。",
        ));
    }
    if integrated || family.is_none_or(|v| v >= (0, 6)) || (bridge.is_some() && !incompatible) {
        return;
    }
    let Some(sodium) = sodium else { return };
    let mut refs = vec![sodium.location()];
    let consumer = consumer_evidence(report, logs, &mut refs);
    let mut f = PreflightFinding::new(
        "FRAPI_BRIDGE_MISSING",
        if consumer {
            Severity::Warning
        } else {
            Severity::Advisory
        },
        vec!["sodium".into(), "indium".into()],
        refs,
        "使用 Fabric Rendering API 的模组需要与当前 Sodium 匹配的 Indium。",
    );
    if !consumer {
        f.confidence = Confidence::Possible;
    }
    findings.push(f);
}

fn release_family(version: &str) -> Option<(u32, u32)> {
    let release = version.split(['+', '-']).next()?;
    let (major, minor) = release.split_once('.')?;
    Some((major.parse().ok()?, minor.split('.').next()?.parse().ok()?))
}

fn bridge_conflict(anomaly: &InspectionAnomaly) -> bool {
    match anomaly {
        InspectionAnomaly::VersionMismatch {
            required_by,
            target_mod_id,
            ..
        } => {
            required_by.mod_id == "indium"
                && matches!(
                    target_mod_id.as_str(),
                    "sodium" | "minecraft" | "fabricloader"
                )
        }
        InspectionAnomaly::Conflict {
            declared_by,
            target_mod_id,
            ..
        } => matches!(
            (declared_by.mod_id.as_str(), target_mod_id.as_str()),
            ("indium", "sodium" | "embeddium") | ("sodium" | "embeddium", "indium")
        ),
        _ => false,
    }
}

fn consumer_evidence(
    report: &InspectionReport,
    logs: &[LogDiagnosticGroup],
    refs: &mut Vec<PreflightEvidence>,
) -> bool {
    let mut consumer = false;
    for anomaly in &report.anomalies {
        if let InspectionAnomaly::MissingDependency {
            target_mod_id,
            required_by,
            ..
        } = anomaly
        {
            if target_mod_id == "indium" {
                refs.extend(
                    required_by
                        .iter()
                        .filter_map(|m| m.source.as_ref())
                        .map(evidence),
                );
                consumer = true;
            }
        }
    }
    for group in logs {
        let sample = group.sample.to_ascii_lowercase();
        if sample.contains("rendereraccess")
            || sample.contains("no renderer registered")
            || sample.contains("fabric rendering api")
        {
            if let Some(path) = group.sources.first() {
                refs.push(PreflightEvidence {
                    source_kind: EvidenceKind::RunLog,
                    relative_path: path.clone(),
                    declared_version: None,
                    first_line: Some(group.first_line),
                    last_line: Some(group.last_line),
                });
            }
            consumer = true;
            break;
        }
    }
    consumer
}
