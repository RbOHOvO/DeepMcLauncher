//! 收集实体与虚拟能力节点，校验关系边并仅在加载顺序子图中检测环。

use std::collections::{BTreeMap, BTreeSet};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::error::DmcResult;
use crate::types::{LoaderKind, ParsedModInfo};

use super::{
    InspectInstanceRequest, InspectedJar, InspectionReport, JarClassification, JarSource,
    VersionRange,
};

/// 参与依赖关系的实体模组或虚拟环境能力。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
pub struct ModLocation {
    /// 节点 ID。通过别名命中时仍保留实际提供方的 ID。
    pub mod_id: String,
    /// 模组、别名或环境能力的版本。
    pub version: String,
    /// 实体模组所在 JAR。
    pub source: Option<JarSource>,
    /// 是否为虚拟环境能力。
    pub is_virtual: bool,
}

/// 玩家可定位的体检异常，按 `kind` 序列化为机器可读类型。
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "SCREAMING_SNAKE_CASE")]
pub enum InspectionAnomaly {
    /// JAR 损坏或扫描超出硬预算。
    CorruptedJar {
        /// 受影响的外层 JAR。
        source: JarSource,
        /// 损坏或超限原因。
        reason: String,
    },
    /// JAR 描述文件所属加载器与实例不兼容。
    WrongLoader {
        /// JAR 所在位置。
        source: JarSource,
        /// 识别出的加载器。
        detected: LoaderKind,
        /// 实例使用的加载器。
        expected: LoaderKind,
    },
    /// 多个不同来源声明相同模组 ID。
    DuplicateModId {
        /// 重复的模组 ID。
        mod_id: String,
        /// 冲突的来源。
        sources: Vec<ModLocation>,
    },
    /// 必选能力缺失，合并所有依赖方的区间要求。
    MissingDependency {
        /// 缺失的能力 ID。
        target_mod_id: String,
        /// 环境能力不可作为自动安装前置的候选。
        is_virtual_env: bool,
        /// 要求此能力的模组位置。
        required_by: Vec<ModLocation>,
        /// 依赖方声明的原始版本区间。
        required_ranges: Vec<String>,
        /// 全部区间的非空交集，无法解析或交集为空时缺省。
        intersected_range: Option<VersionRange>,
    },
    /// 存在所需能力，但已有版本无一满足要求。
    VersionMismatch {
        /// 所需能力 ID。
        target_mod_id: String,
        /// 声明依赖的模组位置。
        required_by: ModLocation,
        /// 原始版本要求。
        required_range: String,
        /// 实际已安装的能力及版本。
        found: Vec<ModLocation>,
        /// 纠偏提示。
        hint: String,
    },
    /// 当前版本命中声明的冲突区间。
    Conflict {
        /// 声明冲突关系的模组位置。
        declared_by: ModLocation,
        /// 冲突能力 ID。
        target_mod_id: String,
        /// 原始冲突版本区间。
        range: String,
        /// 命中冲突区间的已安装能力。
        found: Vec<ModLocation>,
    },
    /// 加载顺序边构成闭环。
    OrderingCycle {
        /// 按边顺序列出的环路节点，末尾重复起点。
        cycle: Vec<ModLocation>,
    },
}
impl InspectionAnomaly {
    /// 收集异常涉及的外层 JAR，供紧凑视图筛选健康模组。
    pub(super) fn collect_affected<'a>(&'a self, affected: &mut BTreeSet<&'a str>) {
        let locations = match self {
            Self::CorruptedJar { source, .. } | Self::WrongLoader { source, .. } => {
                affected.insert(&source.file_name);
                return;
            }
            Self::DuplicateModId { sources, .. } => sources,
            Self::MissingDependency { required_by, .. } => required_by,
            Self::VersionMismatch {
                required_by, found, ..
            }
            | Self::Conflict {
                declared_by: required_by,
                found,
                ..
            } => {
                if let Some(source) = &required_by.source {
                    affected.insert(&source.file_name);
                }
                found
            }
            Self::OrderingCycle { cycle } => cycle,
        };
        for node in locations {
            if let Some(source) = &node.source {
                affected.insert(&source.file_name);
            }
        }
    }
}

struct Node<'a> {
    location: ModLocation,
    module: &'a ParsedModInfo,
    jar: &'a InspectedJar,
}
struct Provider {
    location: ModLocation,
    index: Option<usize>,
}

const LOADERS: &[(LoaderKind, &str)] = &[
    (LoaderKind::Fabric, "fabricloader"),
    (LoaderKind::Fabric, "fabric-loader"),
    (LoaderKind::Quilt, "quilt_loader"),
    (LoaderKind::NeoForge, "neoforge"),
    (LoaderKind::Forge, "forge"),
];

fn environment(request: &InspectInstanceRequest) -> Vec<ModLocation> {
    let node = |id: &str, version: &str| ModLocation {
        mod_id: id.into(),
        version: version.into(),
        source: None,
        is_virtual: true,
    };
    let mut nodes = vec![node("minecraft", &request.mc_version)];
    if request.java_major > 0 {
        nodes.push(node("java", &request.java_major.to_string()));
    }
    for &(kind, id) in LOADERS {
        if kind == request.loader
            || (request.loader == LoaderKind::Quilt && kind == LoaderKind::Fabric)
        {
            nodes.push(node(id, &request.loader_version));
        }
    }
    nodes
}
fn is_env(id: &str) -> bool {
    matches!(id, "minecraft" | "java") || LOADERS.iter().any(|&(_, alias)| alias == id)
}
fn mismatch_hint(id: &str) -> &'static str {
    match id {
        "java" => "切换到依赖区间内的 Java 版本",
        "minecraft" => "切换到依赖区间内的 Minecraft 版本或更换模组",
        id if is_env(id) => "检查并将模组加载器升级或切换到依赖区间内的版本",
        _ => "将前置模组更新或切换到依赖区间内的版本",
    }
}
type Missing<'a> = (BTreeSet<&'a ModLocation>, BTreeSet<(&'a str, bool)>);

fn validate(nodes: &[Node<'_>], report: &mut InspectionReport) {
    let mut providers = BTreeMap::<&str, Vec<Provider>>::new();
    for location in &report.environment {
        providers
            .entry(&location.mod_id)
            .or_default()
            .push(Provider {
                location: location.clone(),
                index: None,
            });
    }
    for (index, node) in nodes.iter().enumerate() {
        let id = node.module.mod_id.as_str();
        let aliases = node.module.provides.iter().map(String::as_str);
        for capability in std::iter::once(id).chain(aliases).collect::<BTreeSet<_>>() {
            if is_env(capability) {
                continue;
            }
            let mut location = node.location.clone();
            if let Some(version) = node
                .jar
                .provided_versions
                .get(capability)
                .filter(|_| capability != id)
            {
                location.version.clone_from(version);
            }
            providers.entry(capability).or_default().push(Provider {
                location,
                index: Some(index),
            });
        }
    }
    for (&id, entries) in &providers {
        // 仅校验外层独立模组 JAR 间的重复 ID；内嵌 Jar-in-Jar（如多个模组同时打包 fabric-api-base）
        // 属于加载器自动按最高版本去重的正常依赖共享，绝非模组重复安装异常。
        let direct = entries.iter().filter(|p| {
            p.index.is_some()
                && p.location.mod_id == id
                && p.location
                    .source
                    .as_ref()
                    .is_some_and(|s| s.nested_entries.is_empty())
        });
        let mut sources: Vec<_> = direct.map(|p| p.location.clone()).collect();
        sources.dedup_by(|a, b| a.source == b.source);
        if sources.len() > 1 {
            report.anomalies.push(InspectionAnomaly::DuplicateModId {
                mod_id: id.into(),
                sources,
            });
        }
    }
    let mut missing = BTreeMap::<&str, Missing>::new();
    let mut ordering = vec![BTreeSet::new(); nodes.len()];
    for (index, node) in nodes.iter().enumerate() {
        let maven = matches!(
            node.jar.loader,
            Some(LoaderKind::Forge | LoaderKind::NeoForge)
        );
        for edge in &node.module.dependencies {
            let id = edge.target_mod_id.as_str();
            let available = providers.get(id).map_or(&[][..], Vec::as_slice);
            if available.is_empty() {
                if edge.kind == "depends" && id != "java" {
                    let (by, requirements) = missing.entry(id).or_default();
                    by.insert(&node.location);
                    requirements.insert((&edge.version_range, maven));
                }
                continue;
            }
            let Ok(range) = parse_range(&edge.version_range, maven) else {
                continue;
            };
            let matching = || {
                available
                    .iter()
                    .filter(|p| range.matches(&p.location.version))
            };
            match edge.kind.as_str() {
                "depends" | "optional"
                    if (edge.kind == "depends" || maven) && matching().next().is_none() =>
                {
                    report.anomalies.push(InspectionAnomaly::VersionMismatch {
                        target_mod_id: id.into(),
                        required_by: node.location.clone(),
                        required_range: edge.version_range.clone(),
                        found: available.iter().map(|p| p.location.clone()).collect(),
                        hint: mismatch_hint(id).into(),
                    });
                }
                "conflicts" => {
                    let found: Vec<_> = matching().map(|p| p.location.clone()).collect();
                    if !found.is_empty() {
                        report.anomalies.push(InspectionAnomaly::Conflict {
                            declared_by: node.location.clone(),
                            target_mod_id: id.into(),
                            range: edge.version_range.clone(),
                            found,
                        });
                    }
                }
                "ordering:before" | "ordering:after" => {
                    let mut targets = matching().filter_map(|provider| provider.index);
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
    for (id, (by, requirements)) in missing {
        let ranges = requirements
            .iter()
            .map(|&(raw, maven)| parse_range(raw, maven));
        let ranges = ranges.collect::<DmcResult<Vec<_>>>().ok();
        let mut required_ranges: Vec<_> = requirements
            .into_iter()
            .map(|(raw, _)| raw.into())
            .collect();
        required_ranges.dedup();
        report.anomalies.push(InspectionAnomaly::MissingDependency {
            target_mod_id: id.into(),
            is_virtual_env: is_env(id),
            required_by: by.into_iter().cloned().collect(),
            required_ranges,
            intersected_range: ranges.as_deref().and_then(VersionRange::intersect_all),
        });
    }
    detect_cycles(&ordering, nodes, &mut report.anomalies);
}
fn parse_range(raw: &str, maven: bool) -> DmcResult<VersionRange> {
    if maven {
        VersionRange::parse_maven(raw)
    } else {
        VersionRange::parse_semver(raw)
    }
}
// 以显式栈跟踪 DFS 活动路径，避免大型模组包将线程栈耗尽。
fn detect_cycles(
    edges: &[BTreeSet<usize>],
    nodes: &[Node<'_>],
    anomalies: &mut Vec<InspectionAnomaly>,
) {
    let (mut positions, mut visited) = (vec![None; nodes.len()], vec![false; nodes.len()]);
    for root in 0..nodes.len() {
        if std::mem::replace(&mut visited[root], true) {
            continue;
        }
        positions[root] = Some(0);
        let mut stack = vec![(root, edges[root].iter())];
        while let Some((current, next)) = stack.last_mut() {
            let Some(&target) = next.next() else {
                positions[*current] = None;
                stack.pop();
                continue;
            };
            if let Some(position) = positions[target] {
                let cycle = stack[position..]
                    .iter()
                    .map(|&(node, _)| node)
                    .chain([target])
                    .map(|node| nodes[node].location.clone())
                    .collect();
                anomalies.push(InspectionAnomaly::OrderingCycle { cycle });
            } else if !std::mem::replace(&mut visited[target], true) {
                positions[target] = Some(stack.len());
                stack.push((target, edges[target].iter()));
            }
        }
    }
}
/// 将在用根 JAR 的关系异常补入报告。
pub(super) fn populate(request: &InspectInstanceRequest, report: &mut InspectionReport) {
    report.environment = environment(request);
    let roots = std::mem::take(&mut report.outer_jars);
    let mut nodes = Vec::new();
    let mut stack: Vec<_> = roots.iter().rev().collect();
    while let Some(jar) = stack.pop() {
        let source = &jar.source;
        match jar.classification {
            JarClassification::UnknownJar => report.unknown_jars.push(source.clone()),
            JarClassification::WrongLoader => {
                report.anomalies.push(InspectionAnomaly::WrongLoader {
                    source: source.clone(),
                    detected: jar.loader.expect("已识别的 JAR 必须有加载器"),
                    expected: request.loader,
                })
            }
            JarClassification::CorruptedJar => {
                report.anomalies.push(InspectionAnomaly::CorruptedJar {
                    source: source.clone(),
                    reason: jar.error.clone().unwrap_or_default(),
                })
            }
            JarClassification::Parsed => {
                for module in &jar.mods {
                    let location = ModLocation {
                        mod_id: module.mod_id.clone(),
                        version: module.version.clone(),
                        source: Some(source.clone()),
                        is_virtual: false,
                    };
                    nodes.push(Node {
                        location,
                        module,
                        jar,
                    });
                }
                stack.extend(jar.nested_mods.iter().rev());
            }
        }
    }
    validate(&nodes, report);
    report.summary.active_mod_count = nodes.len();
    report.outer_jars = roots;
}
