//! Translate scanner integrity details and duplicate module identities into located findings.

use std::collections::BTreeMap;

use super::types::*;
use crate::content::inspector::{
    InspectedJar, InspectionAnomaly, InspectionReport, JarClassification, JarIntegrityIssue,
    JarSource,
};

pub(super) fn layers(report: &InspectionReport) -> Vec<&InspectedJar> {
    fn visit<'a>(jar: &'a InspectedJar, list: &mut Vec<&'a InspectedJar>) {
        list.push(jar);
        for child in &jar.nested_mods {
            visit(child, list);
        }
    }
    let mut list = Vec::new();
    for jar in &report.outer_jars {
        visit(jar, &mut list);
    }
    list
}

pub(super) fn evidence(source: &JarSource) -> PreflightEvidence {
    PreflightEvidence::file(EvidenceKind::Jar, format!("mods/{source}"))
}

pub(super) fn check(
    report: &InspectionReport,
    jars: &[&InspectedJar],
    findings: &mut Vec<PreflightFinding>,
    gaps: &mut Vec<String>,
) {
    let mut declarations = BTreeMap::<&str, Vec<&JarSource>>::new();
    for &jar in jars {
        check_integrity(jar, findings, gaps);
        if jar.classification == JarClassification::Parsed {
            for module in &jar.mods {
                declarations
                    .entry(&module.mod_id)
                    .or_default()
                    .push(&jar.source);
            }
        }
    }
    // The inspector also detects collisions between declared aliases of distinct outer JARs.
    for anomaly in &report.anomalies {
        if let InspectionAnomaly::DuplicateModId { mod_id, sources } = anomaly {
            declarations
                .entry(mod_id)
                .or_default()
                .extend(sources.iter().filter_map(|s| s.source.as_ref()));
        }
    }
    for (id, mut sources) in declarations {
        sources.sort_unstable();
        sources.dedup();
        if sources.len() < 2 {
            continue;
        }
        // Two outer mods bundling the same inner library are resolved by the loader.
        if sources
            .iter()
            .all(|source| !source.nested_entries.is_empty())
        {
            continue;
        }
        findings.push(PreflightFinding::new(
            "DUPLICATE_MOD_ID",
            Severity::Error,
            vec![id.into()],
            sources.into_iter().map(evidence).collect(),
            "核对外层文件及内嵌模组来源，只保留一个兼容版本。",
        ));
    }
}

fn check_integrity(
    jar: &InspectedJar,
    findings: &mut Vec<PreflightFinding>,
    gaps: &mut Vec<String>,
) {
    let issue = match jar.integrity_issue {
        Some(JarIntegrityIssue::ZeroByte) => Some(("JAR_ZERO_BYTE", "重新获取这个空文件。")),
        Some(JarIntegrityIssue::InvalidZip) => {
            Some(("JAR_INVALID_ZIP", "核对下载完整性，替换截断或无效的 JAR。"))
        }
        Some(JarIntegrityIssue::MalformedDescriptor) => Some((
            "JAR_MALFORMED_DESCRIPTOR",
            "检查模组描述文件或更换兼容构件。",
        )),
        Some(JarIntegrityIssue::BudgetExceeded) => Some((
            "JAR_SCAN_BUDGET_EXCEEDED",
            "此文件超过扫描上限，手动核对其内容。",
        )),
        Some(JarIntegrityIssue::Unreadable) => Some(("JAR_UNREADABLE", "检查模组文件的可读性。")),
        None if jar.classification == JarClassification::WrongLoader => {
            Some(("WRONG_LOADER", "切换为适用于此加载器的模组构件。"))
        }
        None => None,
    };
    if let Some((code, hint)) = issue {
        let partial = matches!(
            jar.integrity_issue,
            Some(JarIntegrityIssue::BudgetExceeded | JarIntegrityIssue::Unreadable)
        );
        if partial {
            gaps.push(code.to_lowercase());
        }
        findings.push(PreflightFinding::new(
            code,
            if partial {
                Severity::Warning
            } else {
                Severity::Error
            },
            vec![jar.source.to_string()],
            vec![evidence(&jar.source)],
            hint,
        ));
    }
}
