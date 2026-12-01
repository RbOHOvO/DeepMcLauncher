//! 将实例环境与套娃 JAR 转为可查找的提供方，再把完整索引交给依赖校验器。
//! 虚拟节点来自运行环境；JAR 的别名不能覆盖 Minecraft、Java 或加载器的身份。

mod dependencies;
mod matches;
mod ordering;
mod provider_index;
pub(super) mod required;

use std::collections::{BTreeMap, BTreeSet};

use crate::types::{LoaderKind, ParsedModInfo};

use super::equivalents::{is_builtin_language_provider, normalize_mod_id};
use super::{
    InspectInstanceRequest, InspectedJar, InspectionAnomaly, InspectionReport, JarClassification,
    ModLocation,
};

struct Node<'a> {
    location: ModLocation,
    module: &'a ParsedModInfo,
    jar: &'a InspectedJar,
}

// 两种 ID 索引共用节点的来源和版本，只有生成诊断时才复制嵌套的 JAR 路径。
#[derive(Clone, Copy)]
struct Provider<'a> {
    location: &'a ModLocation,
    version: &'a str,
    node_index: Option<usize>,
}

impl Provider<'_> {
    fn reported_location(&self) -> ModLocation {
        let mut location = self.location.clone();
        if self.version != location.version {
            location.version = self.version.to_owned();
        }
        location
    }
}

#[derive(Default)]
struct Providers<'a> {
    exact: BTreeMap<&'a str, Vec<Provider<'a>>>,
    normalized: BTreeMap<String, Vec<Provider<'a>>>,
}

impl<'a> Providers<'a> {
    fn insert(
        &mut self,
        id: &'a str,
        location: &'a ModLocation,
        version: &'a str,
        node_index: Option<usize>,
    ) {
        let provider = Provider {
            location,
            version,
            node_index,
        };
        self.exact.entry(id).or_default().push(provider);
        self.normalized
            .entry(normalize_mod_id(id))
            .or_default()
            .push(provider);
    }

    fn lookup(&self, id: &str) -> Option<&[Provider<'a>]> {
        self.exact
            .get(id)
            .or_else(|| self.normalized.get(&normalize_mod_id(id)))
            .map(Vec::as_slice)
    }
}

const LOADERS: &[(LoaderKind, &str)] = &[
    (LoaderKind::Fabric, "fabricloader"),
    (LoaderKind::Fabric, "fabric-loader"),
    (LoaderKind::Quilt, "quilt_loader"),
    (LoaderKind::Quilt, "quilt-loader"),
    (LoaderKind::NeoForge, "neoforge"),
    (LoaderKind::Forge, "forge"),
];

const FORGE_LANGUAGE_PROVIDERS: &[&str] = &["javafml", "lowcodefml", "fmlonly", "mclanguage"];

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
    if matches!(request.loader, LoaderKind::Forge | LoaderKind::NeoForge) {
        for &lang in FORGE_LANGUAGE_PROVIDERS {
            nodes.push(node(lang, &request.loader_version));
        }
    }
    nodes
}

fn is_env(id: &str) -> bool {
    let normalized = normalize_mod_id(id);
    matches!(
        normalized.as_str(),
        "minecraft"
            | "java"
            | "fabricloader"
            | "fabric_loader"
            | "quilt_loader"
            | "neoforge"
            | "forge"
    ) || is_builtin_language_provider(id)
}

fn index_providers<'a>(environment: &'a [ModLocation], nodes: &'a [Node<'a>]) -> Providers<'a> {
    let mut providers = Providers::default();
    for location in environment {
        providers.insert(&location.mod_id, location, &location.version, None);
    }
    for (index, node) in nodes.iter().enumerate() {
        let id = node.module.mod_id.as_str();
        if node.module.provides.is_empty() {
            if !is_env(id) {
                providers.insert(id, &node.location, &node.location.version, Some(index));
            }
            continue;
        }
        let aliases = node.module.provides.iter().map(String::as_str);
        for capability in std::iter::once(id).chain(aliases).collect::<BTreeSet<_>>() {
            if is_env(capability) {
                continue;
            }
            // Quilt 可为别名单独声明版本；报错时仍需定位到提供该别名的实体 JAR。
            let version = node
                .jar
                .provided_versions
                .get(capability)
                .filter(|_| capability != id)
                .unwrap_or(&node.location.version);
            providers.insert(capability, &node.location, version, Some(index));
        }
    }
    providers
}

fn report_duplicates(providers: &Providers<'_>, anomalies: &mut Vec<InspectionAnomaly>) {
    for (&id, entries) in &providers.exact {
        if entries.len() < 2 {
            continue;
        }
        // 仅校验外层独立模组 JAR 间的重复 ID；内嵌 Jar-in-Jar（如多个模组同时打包 fabric-api-base）
        // 属于加载器自动按最高版本去重的正常依赖共享，绝非模组重复安装异常。
        let direct = entries.iter().filter(|p| {
            p.node_index.is_some()
                && p.location.mod_id == id
                && p.location
                    .source
                    .as_ref()
                    .is_some_and(|s| s.nested_entries.is_empty())
        });
        let mut sources: Vec<_> = direct.map(|p| p.location.clone()).collect();
        sources.dedup_by(|a, b| a.source == b.source);
        if sources.len() > 1 {
            anomalies.push(InspectionAnomaly::DuplicateModId {
                mod_id: id.into(),
                sources,
            });
        }
    }
}

/// 将在用根 JAR 的关系异常补入报告。
pub(super) fn populate(request: &InspectInstanceRequest, report: &mut InspectionReport) {
    report.environment = environment(request);
    let roots = std::mem::take(&mut report.outer_jars);
    let nodes = collect_nodes(
        request.loader,
        roots.iter(),
        &mut report.anomalies,
        &mut report.unknown_jars,
    );
    let providers = index_providers(&report.environment, &nodes);
    report_duplicates(&providers, &mut report.anomalies);
    dependencies::validate(request.loader, &nodes, &providers, &mut report.anomalies);
    report.summary.active_mod_count = nodes.len();
    report.outer_jars = roots;
}

fn collect_nodes<'a>(
    loader: LoaderKind,
    roots: impl DoubleEndedIterator<Item = &'a InspectedJar>,
    anomalies: &mut Vec<InspectionAnomaly>,
    unknown: &mut Vec<super::JarSource>,
) -> Vec<Node<'a>> {
    let mut nodes = Vec::new();
    let mut stack: Vec<_> = roots.rev().collect();
    while let Some(jar) = stack.pop() {
        let source = &jar.source;
        match jar.classification {
            JarClassification::UnknownJar => unknown.push(source.clone()),
            JarClassification::WrongLoader => {
                if let Some(detected) = jar.loader {
                    anomalies.push(InspectionAnomaly::WrongLoader {
                        source: source.clone(),
                        detected,
                        expected: loader,
                    });
                } else {
                    anomalies.push(InspectionAnomaly::CorruptedJar {
                        source: source.clone(),
                        reason: "已识别为错误加载器但缺少加载器类型信息".into(),
                    });
                }
            }
            JarClassification::CorruptedJar => anomalies.push(InspectionAnomaly::CorruptedJar {
                source: source.clone(),
                reason: jar.error.clone().unwrap_or_default(),
            }),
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
    nodes
}
