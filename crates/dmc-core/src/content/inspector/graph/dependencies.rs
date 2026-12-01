//! 对已建好的提供方索引检查依赖、冲突和版本范围，同一缺失前置合并为一项诊断。
//! 版本范围由声明方的加载器解释；只有明确指定先后关系且目标唯一的边进入顺序图。

use std::collections::{BTreeMap, BTreeSet};

use super::super::equivalents::{
    is_builtin_language_provider, known_equivalents, normalize_mod_id, selectable_alternatives,
};
use super::super::{InspectionAnomaly, ModLocation, VersionRange};
use super::{is_env, ordering, Node, Provider, Providers};
use crate::error::DmcResult;
use crate::types::{LoaderKind, ParsedModDependency};

fn mismatch_hint(id: &str) -> &'static str {
    match id {
        "java" => "切换到依赖区间内的 Java 版本",
        "minecraft" => "切换到依赖区间内的 Minecraft 版本或更换模组",
        id if is_env(id) => "检查并将模组加载器升级或切换到依赖区间内的版本",
        _ => "将前置模组更新或切换到依赖区间内的版本",
    }
}

#[derive(Default)]
struct MissingAccumulator<'a> {
    required_by: BTreeSet<&'a ModLocation>,
    requirements: BTreeSet<(&'a str, bool)>,
    alternatives: BTreeSet<String>,
}

impl<'a> MissingAccumulator<'a> {
    fn record(
        &mut self,
        source: &'a ModLocation,
        edge: &'a ParsedModDependency,
        loader: LoaderKind,
        maven: bool,
    ) {
        self.required_by.insert(source);
        self.requirements.insert((&edge.version_range, maven));
        if !edge.alternatives.is_empty() {
            let target = normalize_mod_id(&edge.target_mod_id);
            self.alternatives.extend(
                edge.alternatives
                    .iter()
                    .filter(|alt| normalize_mod_id(alt) != target)
                    .cloned(),
            );
        }
        self.alternatives
            .extend(selectable_alternatives(loader, &edge.target_mod_id));
    }

    fn into_anomaly(self, id: &str) -> InspectionAnomaly {
        let ranges = self
            .requirements
            .iter()
            .map(|&(raw, maven)| parse_range(raw, maven));
        let ranges = ranges.collect::<DmcResult<Vec<_>>>().ok();
        let mut required_ranges: Vec<_> = self
            .requirements
            .into_iter()
            .map(|(raw, _)| raw.into())
            .collect();
        required_ranges.dedup();
        InspectionAnomaly::MissingDependency {
            target_mod_id: id.into(),
            is_virtual_env: is_env(id),
            required_by: self.required_by.into_iter().cloned().collect(),
            required_ranges,
            intersected_range: ranges.as_deref().and_then(VersionRange::intersect_all),
            alternatives: self.alternatives.into_iter().collect(),
        }
    }
}

enum MatchQuality<'a> {
    /// 精确 ID 或同模组拼写规范化（如 `-`/`_`、大小写）命中，应执行版本区间校验。
    Exact(&'a [Provider<'a>]),
    /// 由不同模组 ID 的显式 `alternatives` 或已知兼容替换族满足（版本体系可能独立）。
    Substitute,
    /// 未安装任何可满足的提供方。
    None,
}

fn has_provider_or_equivalent(providers: &Providers<'_>, loader: LoaderKind, id: &str) -> bool {
    providers.lookup(id).is_some()
        || known_equivalents(loader, id)
            .iter()
            .any(|&eq| providers.lookup(eq).is_some())
}

fn resolve_dependency_match<'a>(
    providers: &'a Providers<'a>,
    loader: LoaderKind,
    edge: &ParsedModDependency,
) -> MatchQuality<'a> {
    if let Some(list) = providers.lookup(&edge.target_mod_id) {
        return MatchQuality::Exact(list);
    }
    // 仅对依赖边做替代与兼容族展开，避免把冲突声明错误扩散到替代模组。
    if edge.kind == "depends" || edge.kind == "optional" {
        if edge
            .alternatives
            .iter()
            .any(|alt| has_provider_or_equivalent(providers, loader, alt))
        {
            return MatchQuality::Substitute;
        }
        let target_norm = normalize_mod_id(&edge.target_mod_id);
        if known_equivalents(loader, &edge.target_mod_id)
            .iter()
            .any(|&eq| normalize_mod_id(eq) != target_norm && providers.lookup(eq).is_some())
        {
            return MatchQuality::Substitute;
        }
    }
    MatchQuality::None
}

pub(super) fn validate(
    loader: LoaderKind,
    nodes: &[Node<'_>],
    providers: &Providers<'_>,
    anomalies: &mut Vec<InspectionAnomaly>,
) {
    let mut missing = BTreeMap::<&str, MissingAccumulator>::new();
    let mut ordering = vec![BTreeSet::new(); nodes.len()];
    for (index, node) in nodes.iter().enumerate() {
        let maven = matches!(
            node.jar.loader,
            Some(LoaderKind::Forge | LoaderKind::NeoForge)
        );
        for (edge_index, edge) in node.module.dependencies.iter().enumerate() {
            let id = edge.target_mod_id.as_str();
            // Quilt `unless` 条件满足时跳过整条依赖。
            if super::matches::visit_unless(edge, providers, |_| true) {
                continue;
            }
            let needs_provider = edge.kind == "depends" || edge.kind == "optional";
            if needs_provider && super::matches::satisfied(node, edge_index, providers) {
                continue;
            }
            if needs_provider && !edge.alternatives.is_empty() {
                // All installed explicitly named alternatives failed their own version range.
                let found: Vec<_> = std::iter::once(&edge.target_mod_id)
                    .chain(&edge.alternatives)
                    .filter_map(|id| providers.lookup(id))
                    .flatten()
                    .map(Provider::reported_location)
                    .collect();
                if !found.is_empty() {
                    if edge.kind == "depends" {
                        anomalies.push(InspectionAnomaly::VersionMismatch {
                            target_mod_id: id.to_owned(),
                            required_by: node.location.clone(),
                            required_range: edge.version_range.clone(),
                            found,
                            hint: mismatch_hint(id).into(),
                        });
                    }
                    continue;
                }
            }
            let available = match resolve_dependency_match(providers, loader, edge) {
                MatchQuality::Exact(list) => list,
                MatchQuality::Substitute => continue,
                MatchQuality::None => {
                    // 未探测 Java 时没有虚拟版本节点，也没有可供体检安装的 Java 模组。
                    if edge.kind == "depends" && id != "java" {
                        missing
                            .entry(id)
                            .or_default()
                            .record(&node.location, edge, loader, maven);
                    }
                    continue;
                }
            };
            // Forge/NeoForge 内置语言提供方（javafml 等）的版本号体系与加载器版本不一一对应，仅检查存在性。
            if is_builtin_language_provider(id) {
                continue;
            }
            let Ok(range) = parse_range(&edge.version_range, maven) else {
                continue;
            };
            let matching = || available.iter().filter(|p| range.matches(p.version));
            match edge.kind.as_str() {
                "depends" | "optional"
                    if (edge.kind == "depends" || maven) && matching().next().is_none() =>
                {
                    anomalies.push(InspectionAnomaly::VersionMismatch {
                        target_mod_id: id.into(),
                        required_by: node.location.clone(),
                        required_range: edge.version_range.clone(),
                        found: available.iter().map(Provider::reported_location).collect(),
                        hint: mismatch_hint(id).into(),
                    });
                }
                "conflicts" => {
                    let found: Vec<_> = matching().map(Provider::reported_location).collect();
                    if !found.is_empty() {
                        anomalies.push(InspectionAnomaly::Conflict {
                            declared_by: node.location.clone(),
                            target_mod_id: id.into(),
                            range: edge.version_range.clone(),
                            found,
                        });
                    }
                }
                "ordering:before" | "ordering:after" => {
                    let mut targets = matching().filter_map(|provider| provider.node_index);
                    if let (Some(target), None) = (targets.next(), targets.next()) {
                        let (before, after) = if edge.kind == "ordering:before" {
                            (index, target)
                        } else {
                            (target, index)
                        };
                        ordering[before].insert(after);
                    }
                }
                _ => {}
            }
        }
    }
    anomalies.extend(
        missing
            .into_iter()
            .map(|(id, record)| record.into_anomaly(id)),
    );
    ordering::detect_cycles(&ordering, nodes, anomalies);
}

pub(super) fn parse_range(raw: &str, maven: bool) -> DmcResult<VersionRange> {
    if maven {
        VersionRange::parse_maven(raw)
    } else {
        VersionRange::parse_semver(raw)
    }
}
