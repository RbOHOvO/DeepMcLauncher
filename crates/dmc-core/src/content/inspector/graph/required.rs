//! Required capabilities and their concrete, loader-compatible providers for clone trials.

use super::super::{InspectedJar, InspectionAnomaly, InspectionReport, ModLocation};
use super::provider_index::ProviderIndex;
use super::{collect_nodes, dependencies, index_providers, matches};
use crate::types::LoaderKind;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, OnceLock};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderProof {
    Environment,
    Declared,
    Alias,
    Alternative,
    Unless,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct RequiredProvider {
    pub location: ModLocation,
    pub proof: ProviderProof,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RequiredEdge {
    pub consumer: ModLocation,
    pub capability: String,
    pub providers: Vec<RequiredProvider>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RequiredProviderGraph {
    loader: LoaderKind,
    roots: Vec<InspectedJar>,
    environment: Vec<ModLocation>,
    requirements: BTreeMap<String, Vec<RequiredEdge>>,
    baseline_problems: BTreeSet<ProjectionProblem>,
    #[serde(skip)]
    index: OnceLock<Arc<ProviderIndex>>,
}

impl RequiredProviderGraph {
    /// Build a persistable projection from one scan, retaining declared aliases and nested owners.
    pub fn new(loader: LoaderKind, report: &InspectionReport) -> Self {
        let mut roots = report.outer_jars.clone();
        for jar in &mut roots {
            trim_presentation(jar);
        }
        let nodes = collect_nodes(loader, roots.iter(), &mut Vec::new(), &mut Vec::new());
        let providers = index_providers(&report.environment, &nodes);
        let mut requirements = BTreeMap::<String, Vec<RequiredEdge>>::new();
        for node in &nodes {
            let owner = format!("mods/{}", node.jar.source.file_name);
            for (i, dep) in node
                .module
                .dependencies
                .iter()
                .enumerate()
                .filter(|(_, d)| d.kind == "depends")
            {
                requirements
                    .entry(owner.clone())
                    .or_default()
                    .push(RequiredEdge {
                        consumer: node.location.clone(),
                        capability: dep.target_mod_id.clone(),
                        providers: matches::declared(node, i, &providers),
                    });
            }
        }
        Self {
            loader,
            roots,
            environment: report.environment.clone(),
            requirements,
            baseline_problems: problems(&report.anomalies),
            index: OnceLock::new(),
        }
    }

    pub fn outer_paths(&self) -> BTreeSet<String> {
        self.roots
            .iter()
            .map(|root| format!("mods/{}", root.source.file_name))
            .collect()
    }

    pub fn requirements(&self) -> &BTreeMap<String, Vec<RequiredEdge>> {
        &self.requirements
    }

    /// Add a concrete provider for each required capability, including conditional exceptions.
    pub fn closure(&self, roots: &BTreeSet<String>) -> Option<BTreeSet<String>> {
        let index = self.index();
        let mut mask = index.mask(roots);
        index.close(&mut mask, &mut Vec::new())?;
        let mut enabled = index.paths(&mask);
        // Public callers can also supply paths outside the inventory. They have no edges.
        enabled.extend(
            roots
                .iter()
                .filter(|path| index.id(path).is_none())
                .cloned(),
        );
        Some(enabled)
    }

    pub(crate) fn index(&self) -> &ProviderIndex {
        self.index
            .get_or_init(|| Arc::new(ProviderIndex::build(self)))
    }

    /// The real inspector validates projected optional/conflict/ordering edges as well.
    pub fn admits(&self, enabled: &BTreeSet<String>) -> bool {
        let selected = self
            .roots
            .iter()
            .filter(|root| enabled.contains(&format!("mods/{}", root.source.file_name)));
        let mut anomalies = Vec::new();
        let nodes = collect_nodes(self.loader, selected, &mut anomalies, &mut Vec::new());
        let providers = index_providers(&self.environment, &nodes);
        dependencies::validate(self.loader, &nodes, &providers, &mut anomalies);
        problems(&anomalies).is_subset(&self.baseline_problems)
    }

    /// Edges whose sole provider occupies a different physical JAR.
    pub(crate) fn mandatory_links(&self) -> BTreeMap<String, BTreeSet<String>> {
        let index = self.index();
        self.outer_paths()
            .into_iter()
            .map(|owner| {
                let targets = index.mandatory(&owner).cloned().collect();
                (owner, targets)
            })
            .collect()
    }

    pub(crate) fn complete(&self) -> bool {
        self.requirements
            .values()
            .flatten()
            .all(|dep| !dep.providers.is_empty())
            && self.roots.iter().all(|root| {
                !matches!(
                    root.integrity_issue,
                    Some(
                        super::super::JarIntegrityIssue::BudgetExceeded
                            | super::super::JarIntegrityIssue::Unreadable
                    )
                )
            })
    }
}

pub(super) fn outer_path(p: &RequiredProvider) -> Option<String> {
    p.location
        .source
        .as_ref()
        .map(|s| format!("mods/{}", s.file_name))
}

fn trim_presentation(jar: &mut InspectedJar) {
    jar.top_level_packages.clear();
    for module in &mut jar.mods {
        module.display_name = None;
    }
    for child in &mut jar.nested_mods {
        trim_presentation(child);
    }
}

/// Store individual edges: losing one baseline offender cannot mask a newly broken consumer.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
enum ProjectionProblem {
    Missing(ModLocation, String),
    Version(ModLocation, String, String),
    Conflict(ModLocation, String, ModLocation),
    Ordering(Vec<ModLocation>),
}

fn problems(anomalies: &[InspectionAnomaly]) -> BTreeSet<ProjectionProblem> {
    let mut keys = BTreeSet::new();
    for anomaly in anomalies {
        match anomaly {
            InspectionAnomaly::MissingDependency {
                target_mod_id,
                required_by,
                ..
            } => {
                for node in required_by {
                    keys.insert(ProjectionProblem::Missing(
                        node.clone(),
                        target_mod_id.clone(),
                    ));
                }
            }
            InspectionAnomaly::VersionMismatch {
                target_mod_id,
                required_by,
                required_range,
                ..
            } => {
                keys.insert(ProjectionProblem::Version(
                    required_by.clone(),
                    target_mod_id.clone(),
                    required_range.clone(),
                ));
            }
            InspectionAnomaly::Conflict {
                declared_by,
                target_mod_id,
                found,
                ..
            } => {
                for node in found {
                    keys.insert(ProjectionProblem::Conflict(
                        declared_by.clone(),
                        target_mod_id.clone(),
                        node.clone(),
                    ));
                }
            }
            InspectionAnomaly::OrderingCycle { cycle } => {
                keys.insert(ProjectionProblem::Ordering(cycle.clone()));
            }
            _ => {}
        }
    }
    keys
}
