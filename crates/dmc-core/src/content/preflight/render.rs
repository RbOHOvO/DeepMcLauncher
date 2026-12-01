//! Diagnose independently identified renderer installations and Fabric rendering API bridges.

mod frapi;

use std::collections::BTreeMap;

use super::{jar::evidence, types::*};
use crate::content::crash::LogDiagnosticGroup;
use crate::content::inspector::{
    InspectedJar, InspectionAnomaly, InspectionReport, JarClassification, JarSource,
};
use crate::LoaderKind;

const IDS: &[&str] = &[
    "optifine",
    "sodium",
    "embeddium",
    "rubidium",
    "iris",
    "oculus",
    "indium",
    "fabric-api",
];

struct Identity<'a> {
    source: &'a JarSource,
    version: Option<&'a str>,
    confidence: Confidence,
}

impl Identity<'_> {
    fn location(&self) -> PreflightEvidence {
        let mut location = evidence(self.source);
        location.declared_version = self.version.map(str::to_owned);
        location
    }
}

type Inventory<'a> = BTreeMap<&'static str, Vec<Identity<'a>>>;

fn identities<'a>(jars: &[&'a InspectedJar]) -> Inventory<'a> {
    let mut map = Inventory::new();
    for &jar in jars {
        for &id in IDS {
            let found = declared_version(jar, id);
            let confidence = if found.is_some() || (id == "optifine" && jar.optifine_marker) {
                Confidence::Confirmed
            } else if jar.classification == JarClassification::UnknownJar
                && jar.depth == 0
                && jar
                    .source
                    .file_name
                    .to_ascii_lowercase()
                    .strip_prefix(id)
                    .is_some_and(|s| s.starts_with(['-', '_', '.']))
            {
                Confidence::Possible
            } else {
                continue;
            };
            map.entry(id).or_default().push(Identity {
                source: &jar.source,
                version: found,
                confidence,
            });
        }
    }
    map
}

fn declared_version<'a>(jar: &'a InspectedJar, id: &str) -> Option<&'a str> {
    if jar.classification != JarClassification::Parsed {
        return None;
    }
    let mut alias_version = None;
    for module in &jar.mods {
        if module.mod_id == id {
            return Some(&module.version);
        }
        if module.provides.iter().any(|alias| alias == id) {
            alias_version = Some(
                jar.provided_versions
                    .get(id)
                    .unwrap_or(&module.version)
                    .as_str(),
            );
        }
    }
    alias_version
}

pub(super) fn check(
    loader: LoaderKind,
    report: &InspectionReport,
    jars: &[&InspectedJar],
    logs: &[LogDiagnosticGroup],
    findings: &mut Vec<PreflightFinding>,
) {
    let map = identities(jars);
    for (a, b) in [
        ("optifine", "sodium"),
        ("optifine", "embeddium"),
        ("optifine", "iris"),
        ("optifine", "oculus"),
        ("sodium", "embeddium"),
        ("rubidium", "embeddium"),
    ] {
        let Some((left, right)) = map.get(a).zip(map.get(b)) else {
            continue;
        };
        // Prefer descriptor evidence to filename guesses and avoid quadratic scans on duplicate IDs.
        let mut right: Vec<_> = right.iter().collect();
        right.sort_by_key(|r| (r.confidence, r.source));
        let second = right.iter().find(|r| r.source != right[0].source).copied();
        let pair = left
            .iter()
            .filter_map(|l| {
                let r = if l.source != right[0].source {
                    right[0]
                } else {
                    second?
                };
                Some((l.confidence.max(r.confidence), l, r))
            })
            .min_by_key(|(confidence, l, r)| (*confidence, l.source, r.source));
        if let Some((confidence, ls, rs)) = pair {
            let mut f = PreflightFinding::new(
                "RENDERER_STACK_CONFLICT",
                Severity::Error,
                vec![a.into(), b.into()],
                vec![ls.location(), rs.location()],
                "检查这两个渲染组件，在副本中禁用其中一个后重试。",
            );
            f.confidence = confidence;
            if confidence == Confidence::Possible {
                f.severity = Severity::Warning;
            }
            findings.push(f);
        }
    }
    shader_loader_requirements(report, findings);
    if loader == LoaderKind::Fabric {
        frapi::check(&map, report, logs, findings);
    }
}

// Shader-loader forks differ. Only installed dependency metadata establishes
// their renderer compatibility; names alone cannot prove a version conflict.
fn shader_loader_requirements(report: &InspectionReport, findings: &mut Vec<PreflightFinding>) {
    for anomaly in &report.anomalies {
        let (owner, id, providers) = match anomaly {
            InspectionAnomaly::Conflict {
                declared_by,
                target_mod_id,
                found,
                ..
            } => (declared_by, target_mod_id, found.as_slice()),
            InspectionAnomaly::VersionMismatch {
                required_by,
                target_mod_id,
                found,
                ..
            } => (required_by, target_mod_id, found.as_slice()),
            _ => continue,
        };
        let shader = |id: &str| matches!(id, "iris" | "oculus");
        let renderer = |id: &str| matches!(id, "sodium" | "embeddium" | "rubidium" | "optifine");
        if !((shader(&owner.mod_id) && renderer(id)) || (renderer(&owner.mod_id) && shader(id))) {
            continue;
        }
        let mut refs: Vec<_> = owner.source.iter().map(evidence).collect();
        refs.extend(
            providers
                .iter()
                .filter_map(|m| m.source.as_ref())
                .map(evidence),
        );
        findings.push(PreflightFinding::new(
            "RENDERER_STACK_CONFLICT",
            Severity::Error,
            vec![owner.mod_id.clone(), id.clone()],
            refs,
            "按已安装模组声明的版本约束匹配渲染器及光影加载器。",
        ));
    }
}
