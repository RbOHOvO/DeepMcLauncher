//! 按根 JAR 扫描在用模组，聚合依赖图、包名索引和面向玩家及 AI 的体检报告。

mod graph;
mod parsers;
mod version;
mod zip_index;

#[cfg(test)]
mod tests;

pub use graph::{InspectionAnomaly, ModLocation};
pub use parsers::{
    parse_jar_for_instance_loader, FabricMetaParser, ForgeMetaParser, JarParseOutcome,
    NeoForgeMetaParser, QuiltMetaParser,
};
pub use version::{ParsedVersion, VersionRange};
pub use zip_index::{
    BudgetedZipIndex, InspectorCache, JarScanBudget, JarScanBudgetConfig, MAX_DESCRIPTOR_BYTES,
    MAX_JIJ_DEPTH, MAX_TREE_ENTRIES, MAX_TREE_READ_BYTES,
};

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Write as _};
use std::fs::{self, File};
use std::io::{BufReader, Cursor};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::UNIX_EPOCH;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::error::{DmcError, DmcResult};
use crate::security::{RedactionExit, Redactor};
use crate::traits::ReadOnlyZipIndex;
use crate::types::{LoaderKind, ParsedModInfo};

use parsers::parse_with_aliases;
use zip_index::{CacheScope, FileFingerprint};

/// 待体检版本的模组目录、运行环境和每棵 JAR 树的扫描上限。
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct InspectInstanceRequest {
    /// 版本的模组目录，目录尚未创建时视为空。
    pub mods_dir: PathBuf,
    /// 当前 Minecraft 版本。
    pub mc_version: String,
    /// 当前 Java 主版本。
    pub java_major: u32,
    /// 当前模组加载器。
    pub loader: LoaderKind,
    /// 当前模组加载器版本。
    pub loader_version: String,
    /// 每个根 JAR 独立使用的预算。
    #[serde(default)]
    pub budget: JarScanBudgetConfig,
}

/// 根 JAR 文件名及内部条目链，用于定位套娃模组和异常。
#[derive(
    Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
pub struct JarSource {
    /// 模组目录下的外层文件名。
    pub file_name: String,
    /// 从外到内的嵌套条目路径，外层 JAR 的列表为空。
    pub nested_entries: Vec<String>,
}

impl fmt::Display for JarSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.file_name)?;
        for entry in &self.nested_entries {
            write!(f, "!/{entry}")?;
        }
        Ok(())
    }
}

/// JAR 的加载器匹配与完整性状态。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum JarClassification {
    /// 匹配当前加载器，模组可参与体检。
    Parsed,
    /// 文件损坏、描述文件无效或超出扫描预算。
    CorruptedJar,
    /// 已识别为另一加载器的模组。
    WrongLoader,
    /// 完好但无支持的描述文件。
    #[default]
    #[serde(rename = "UNKNOWN")]
    UnknownJar,
}

/// 一层 JAR 的展示信息及其嵌套子模组。
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct InspectedJar {
    /// JAR 的完整来源链。
    pub source: JarSource,
    /// 直接父 JAR 的来源，根 JAR 此项为空。
    pub parent_jar: Option<JarSource>,
    /// 根为零的嵌套深度。
    pub depth: usize,
    /// 当前层的完整性与加载器状态。
    pub classification: JarClassification,
    /// 从描述文件识别的加载器。
    pub loader: Option<LoaderKind>,
    /// 本层描述文件中声明的模组。
    pub mods: Vec<ParsedModInfo>,
    /// Quilt 别名独立声明的版本。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub provided_versions: BTreeMap<String, String>,
    /// 默认折叠展示的内嵌 JAR。
    pub nested_mods: Vec<InspectedJar>,
    /// 本层及已扫描的内嵌 JAR 的 Java 包名前缀。
    pub top_level_packages: Vec<String>,
    /// 损坏或扫描超限的原因。
    pub error: Option<String>,
}

/// 从 Java 包名前缀反查外层模组 JAR 的索引条目。
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ModPackageIndexEntry {
    /// 外层 JAR 声明的模组 ID。
    pub mod_id: String,
    /// 模组目录下的外层 JAR 文件名。
    pub file_name: String,
    /// 外层及已扫描的内嵌 JAR 包名前缀。
    pub top_level_packages: Vec<String>,
}

/// 体检扫描和异常计数。
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct InspectionSummary {
    /// 激活的外层 JAR 数。
    pub outer_jar_count: usize,
    /// 纳入图的实体模组数量，含内嵌模组。
    pub active_mod_count: usize,
    /// 异常数，未知格式单独统计。
    pub error_count: usize,
    /// 未知格式 JAR 数，含内嵌层。
    pub unknown_count: usize,
    /// 已禁用的外层 JAR 数。
    pub disabled_count: usize,
}

/// 模组关系图体检结果。
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct InspectionReport {
    /// 以外层 JAR 为根、可折叠展开的模组清单。
    pub outer_jars: Vec<InspectedJar>,
    /// 体检发现的结构化异常。
    pub anomalies: Vec<InspectionAnomaly>,
    /// 未识别格式的 JAR 来源。
    pub unknown_jars: Vec<JarSource>,
    /// 已禁用 JAR 的文件名。
    pub disabled_jars: Vec<String>,
    /// 参与依赖校验的虚拟环境节点。
    pub environment: Vec<ModLocation>,
    /// 崩溃栈反查使用的包名索引。
    pub package_index: Vec<ModPackageIndexEntry>,
    /// 体检计数。
    pub summary: InspectionSummary,
}

impl InspectionReport {
    /// 输出异常置顶、健康外层模组压成一行的文本，并执行出站脱敏。
    pub fn to_ai_compact_view(&self) -> String {
        self.to_redacted_ai_compact_view(&Redactor::default())
    }

    /// 使用调用方共享的实时秘密词典生成紧凑视图。
    pub fn to_redacted_ai_compact_view(&self, redactor: &Redactor) -> String {
        let mut text = String::from("模组体检异常\n");
        let mut affected = BTreeSet::new();
        for anomaly in &self.anomalies {
            anomaly.collect_affected(&mut affected);
            // 每行一个结构化异常，保留缺失依赖的所有来源和交集证据。
            let line = serde_json::to_string(anomaly).unwrap_or_default();
            let _ = writeln!(text, "{line}");
        }
        for source in &self.unknown_jars {
            let _ = writeln!(text, "未知格式 {}", source.to_string().escape_debug());
        }
        text.push_str("健康外层模组");
        for jar in &self.outer_jars {
            if jar.classification == JarClassification::Parsed
                && !affected.contains(jar.source.file_name.as_str())
            {
                for module in &jar.mods {
                    let id = module.mod_id.escape_debug();
                    let version = module.version.escape_debug();
                    let _ = write!(text, " {id}@{version}");
                }
            }
        }
        redactor.redact_for_exit(RedactionExit::LlmRequest, &text)
    }
}

impl InspectorCache {
    /// 复用该缓存体检一个版本。
    pub fn inspect(&self, request: &InspectInstanceRequest) -> DmcResult<InspectionReport> {
        let directory = match request.mods_dir.canonicalize() {
            Ok(path) => path,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Ok(build_report(request, Vec::new(), Vec::new()))
            }
            Err(err) => return Err(err.into()),
        };
        let entries = fs::read_dir(&directory)?;
        let scope = (directory, request.loader, request.budget);
        let (mut active, mut disabled) = (Vec::new(), Vec::new());
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let lower = name.to_ascii_lowercase();
            let disabled_jar = lower.ends_with(".jar.disabled");
            if !(lower.ends_with(".jar") || disabled_jar) || !entry.file_type()?.is_file() {
                continue;
            }
            if disabled_jar {
                disabled.push(name);
            } else {
                active.push((name, entry.path()));
            }
        }
        active.sort_unstable();
        disabled.sort_unstable();
        let workers = std::thread::available_parallelism()
            .map_or(1, usize::from)
            .min(4);
        let chunk_size = active.len().div_ceil(workers).max(1);
        let scan = |(name, path): &(String, PathBuf)| self.scan_cached(&scope, name, path);
        let roots = std::thread::scope(|threads| {
            let jobs: Vec<_> = active
                .chunks(chunk_size)
                .map(|chunk| threads.spawn(|| chunk.iter().map(scan).collect::<Vec<_>>()))
                .collect();
            jobs.into_iter()
                .flat_map(|job| job.join().expect("JAR 扫描线程异常结束"))
                .collect()
        });
        Ok(build_report(request, roots, disabled))
    }

    fn scan_cached(&self, scope: &CacheScope, name: &str, path: &Path) -> InspectedJar {
        let key = fingerprint(path);
        let roots = self.roots.lock().unwrap();
        let cached = key
            .as_ref()
            .and_then(|key| roots.get(scope)?.get(key))
            .cloned();
        drop(roots);
        if let Some(cached) = cached {
            return cached;
        }
        let source = JarSource {
            file_name: name.to_owned(),
            nested_entries: Vec::new(),
        };
        let result = scan_root(path, scope.1, scope.2, source.clone()).unwrap_or_else(|error| {
            InspectedJar {
                classification: JarClassification::CorruptedJar,
                error: Some(format!("{}。建议移入回收区后重新下载", error.message)),
                ..empty_jar(source)
            }
        });
        if let Some(key) = key.filter(|key| fingerprint(path).as_ref() == Some(key)) {
            let mut roots = self.roots.lock().unwrap();
            let roots = roots.entry(scope.clone()).or_default();
            roots.retain(|existing, _| existing.0 != key.0 || *existing == key);
            roots.insert(key, result.clone());
        }
        result
    }
}

fn fingerprint(path: &Path) -> Option<FileFingerprint> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let nanos = match meta.modified().ok()?.duration_since(UNIX_EPOCH) {
        Ok(duration) => duration.as_nanos() as i128,
        Err(error) => -(error.duration().as_nanos() as i128),
    };
    Some((path.file_name()?.to_os_string(), nanos, meta.len()))
}

/// 使用进程共享的增量缓存体检一个版本。
pub fn inspect_instance(request: &InspectInstanceRequest) -> DmcResult<InspectionReport> {
    static CACHE: LazyLock<InspectorCache> = LazyLock::new(InspectorCache::default);
    CACHE.inspect(request)
}

fn empty_jar(source: JarSource) -> InspectedJar {
    let mut parent = source.clone();
    let parent_jar = parent.nested_entries.pop().map(|_| parent);
    InspectedJar {
        depth: source.nested_entries.len(),
        source,
        parent_jar,
        ..InspectedJar::default()
    }
}

fn scan_root(
    path: &Path,
    loader: LoaderKind,
    config: JarScanBudgetConfig,
    source: JarSource,
) -> DmcResult<InspectedJar> {
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(DmcError::invalid_params("模组文件必须是实体文件"));
    }
    let file = File::open(path).map_err(|_| DmcError::invalid_params("无法打开模组文件"))?;
    let budget = JarScanBudget::new(config);
    let zip = BudgetedZipIndex::new(BufReader::new(file), budget.clone())?;
    scan_jar(&zip, loader, &budget, source)
}

fn scan_jar<R: std::io::Read + std::io::Seek + Send>(
    zip: &BudgetedZipIndex<R>,
    loader: LoaderKind,
    budget: &JarScanBudget,
    source: JarSource,
) -> DmcResult<InspectedJar> {
    let (outcome, provided_versions) = parse_with_aliases(zip, loader)?;
    let (classification, meta) = match outcome {
        JarParseOutcome::Unknown => {
            return Ok(InspectedJar {
                top_level_packages: zip.collect_top_level_packages(),
                ..empty_jar(source)
            })
        }
        JarParseOutcome::CorruptedJar(error) => return Err(error),
        JarParseOutcome::Parsed(meta) => (JarClassification::Parsed, meta),
        JarParseOutcome::WrongLoader { meta, .. } => (JarClassification::WrongLoader, meta),
    };
    let mut jar = InspectedJar {
        classification,
        loader: Some(meta.loader),
        mods: meta.mods,
        provided_versions,
        top_level_packages: meta.top_level_packages,
        ..empty_jar(source)
    };
    for entry in meta.nested_jar_paths.into_iter().collect::<BTreeSet<_>>() {
        let mut child = jar.source.clone();
        child.nested_entries.push(entry.clone());
        let result = (|| {
            budget.check_depth(child.nested_entries.len())?;
            let bytes = zip.read_nested_jar_bytes(&entry)?;
            let nested = BudgetedZipIndex::new(Cursor::new(bytes), budget.clone())?;
            scan_jar(&nested, loader, budget, child)
        })();
        let nested = result.map_err(|mut err| {
            err.message = format!("{entry} 中的 {}", err.message);
            err
        })?;
        jar.top_level_packages
            .extend(nested.top_level_packages.iter().cloned());
        jar.nested_mods.push(nested);
    }
    jar.top_level_packages.sort_unstable();
    jar.top_level_packages.dedup();
    Ok(jar)
}

fn build_report(
    request: &InspectInstanceRequest,
    outer_jars: Vec<InspectedJar>,
    disabled_jars: Vec<String>,
) -> InspectionReport {
    let mut report = InspectionReport {
        outer_jars,
        disabled_jars,
        ..InspectionReport::default()
    };
    graph::populate(request, &mut report);
    report.summary.outer_jar_count = report.outer_jars.len();
    report.summary.error_count = report.anomalies.len();
    report.summary.unknown_count = report.unknown_jars.len();
    report.summary.disabled_count = report.disabled_jars.len();
    for jar in &report.outer_jars {
        if jar.classification != JarClassification::Parsed {
            continue;
        }
        for module in &jar.mods {
            report.package_index.push(ModPackageIndexEntry {
                mod_id: module.mod_id.clone(),
                file_name: jar.source.file_name.clone(),
                top_level_packages: jar.top_level_packages.clone(),
            });
        }
    }
    report
}
