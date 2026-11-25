//! 离线联合诊断、堆栈反查与崩溃导出共用的有界证据采集。

mod bundle;
mod rules;

use self::bundle::{instance_root, is_link, redact_lines, write_redacted_lines};
use crate::error::{DmcError, DmcResult};
use crate::security::{RedactionExit::ToolResult, Redactor};
use crate::storage::validate_id;
pub use bundle::{export_redacted_crash_bundle, CrashBundleExportResult, CrashBundleRequest};
use regex::Regex;
use rules::Evidence;
pub use rules::{CrashFinding, CrashRuleId, SuggestedAction, SuggestedActionKind};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, Metadata};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::SystemTime;

/// 可独立由体检索引生成的 Mod 与 Java 包名对应关系。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModPackageMapping {
    /// Mod 的加载器标识。
    pub mod_id: String,
    /// 提供这些包名的 JAR 文件名。
    pub file_name: String,
    /// Mod 元数据中的展示名。
    pub display_name: Option<String>,
    /// 完整 Java 包名，可带尾部句点。
    pub packages: Vec<String>,
}

/// 离线崩溃诊断所需的实例与启动上下文。
#[derive(Debug, Clone, Default)]
pub struct CrashAnalyzeInput {
    /// 实例的根目录。
    pub instance_root: PathBuf,
    /// 已知的游戏进程退出码。
    pub exit_code: Option<i32>,
    /// 本次运行的标识，用于选取启动器游戏日志。
    pub run_id: Option<String>,
    /// 调用方保留的额外日志尾段。
    pub extra_log_tail: Option<String>,
    /// 体检提供的 Java 包名前缀及归属索引。
    pub package_index: Vec<ModPackageMapping>,
}

/// 具有可归属堆栈证据的候选 Mod。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SuspectMod {
    /// Mod 的加载器标识。
    pub mod_id: String,
    /// 提供对应 Java 包的 JAR 文件名。
    pub file_name: String,
    /// Mod 的展示名。
    pub display_name: Option<String>,
    /// 展示命中证据时使用的“高度嫌疑 Mod”措辞。
    pub confidence_label: String,
    /// 去重后的堆栈行命中数。
    pub hit_count: usize,
    /// 实际命中的堆栈行。
    pub matched_frames: Vec<String>,
}

/// 崩溃诊断输出，包含已脱敏的证据和堆栈。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrashAnalysisReport {
    /// 已知的游戏进程退出码。
    pub exit_code: Option<i32>,
    /// 按根因确定性排列的诊断项。
    pub findings: Vec<CrashFinding>,
    /// 按命中数从高到低排列的候选 Mod。
    pub suspect_mods: Vec<SuspectMod>,
    /// 面向玩家的离线诊断摘要。
    pub summary_zh: String,
    /// 离线证据尚未指向单一明确的自动修复时为真。
    pub ai_handoff_recommended: bool,
}

const ANALYSIS_LIMIT: u64 = 2 * 1024 * 1024;
/// 联合分析实例的近期崩溃证据与包名索引。
pub fn analyze_crash(
    input: &CrashAnalyzeInput,
    redactor: &Redactor,
) -> DmcResult<CrashAnalysisReport> {
    let root = instance_root(&input.instance_root)?;
    let mut texts = Vec::new();
    for source in sources(&root, input.run_id.as_deref(), 1, 1)? {
        let Some(file) = open_instance_file(&root, &source.path)? else {
            continue;
        };
        let mut text = Vec::new();
        write_redacted_lines(
            file,
            &mut text,
            ANALYSIS_LIMIT,
            source.tail,
            redactor,
            ToolResult,
        )?;
        texts.push(Evidence {
            text: String::from_utf8(text).expect("redacted UTF-8"),
            native_report: source.native,
        });
    }
    if let Some(extra) = &input.extra_log_tail {
        let mut tail = extra.as_bytes();
        if tail.len() > ANALYSIS_LIMIT as usize {
            tail = tail[tail.len() - ANALYSIS_LIMIT as usize..]
                .splitn(2, |&b| b == b'\n')
                .nth(1)
                .unwrap_or_default();
        }
        let mut text = Vec::new();
        redact_lines(tail, &mut text, true, redactor, ToolResult)?;
        texts.push(Evidence {
            text: String::from_utf8(text).expect("redacted UTF-8"),
            native_report: false,
        });
    }
    let mut findings = rules::evaluate(&texts);
    for finding in &mut findings {
        finding.summary_zh = redactor.redact_for_exit(ToolResult, &finding.summary_zh);
    }
    let suspect_mods = suspects(&texts, &input.package_index, redactor);
    let summary_zh = findings
        .first()
        .map(|finding| finding.summary_zh.clone())
        .unwrap_or_else(|| redactor.redact_for_exit(ToolResult, "离线规则未确认崩溃原因。"));
    use SuggestedActionKind::{AddFirstThreadArgument, AutoSelectJava, IncreaseHeap};
    let auto_fix = findings.len() == 1
        && findings[0].suggested_actions.iter().any(|action| {
            matches!(
                action.kind,
                IncreaseHeap | AutoSelectJava | AddFirstThreadArgument
            )
        });
    Ok(CrashAnalysisReport {
        exit_code: input.exit_code,
        findings,
        suspect_mods,
        summary_zh,
        ai_handoff_recommended: !auto_fix,
    })
}

fn suspects(
    texts: &[Evidence],
    index: &[ModPackageMapping],
    redactor: &Redactor,
) -> Vec<SuspectMod> {
    type Owner<'a> = (&'a str, &'a str);
    let mut owners: BTreeMap<&str, Option<Owner<'_>>> = BTreeMap::new();
    let mut mappings = BTreeMap::new();
    for item in index {
        let owner = (item.mod_id.as_str(), item.file_name.as_str());
        mappings
            .entry(owner)
            .or_insert(item.display_name.as_deref());
        for package in &item.packages {
            let package = package.trim_end_matches('.');
            if package.is_empty() {
                continue;
            }
            owners
                .entry(package)
                .and_modify(|current| {
                    if *current != Some(owner) {
                        *current = None;
                    }
                })
                .or_insert(Some(owner));
        }
    }
    let mut hits: BTreeMap<Owner<'_>, BTreeSet<&str>> = BTreeMap::new();
    for line in texts.iter().flat_map(|source| source.text.lines()) {
        let Some(class) = stack_class(line) else {
            continue;
        };
        if FRAMEWORKS.iter().any(|prefix| class.starts_with(prefix)) {
            continue;
        }
        let owner = class
            .rmatch_indices('.')
            .find_map(|(end, _)| owners.get(&class[..end]));
        if let Some(Some(owner)) = owner {
            hits.entry(*owner).or_default().insert(line.trim());
        }
    }
    let clean = |text| redactor.redact_for_exit(ToolResult, text);
    let mut result: Vec<_> = hits
        .into_iter()
        .map(|((mod_id, file_name), frames)| SuspectMod {
            mod_id: clean(mod_id),
            file_name: clean(file_name),
            display_name: mappings[&(mod_id, file_name)].map(clean),
            confidence_label: "高度嫌疑 Mod".to_owned(),
            hit_count: frames.len(),
            matched_frames: frames.into_iter().map(str::to_owned).collect(),
        })
        .collect();
    result.sort_by_key(|item| std::cmp::Reverse(item.hit_count));
    result
}

const FRAMEWORKS: &[&str] = &[
    "java.",
    "javax.",
    "sun.",
    "jdk.",
    "net.minecraft.",
    "com.mojang.",
    "org.lwjgl.",
    "io.netty.",
    "com.google.",
    "org.apache.",
    "org.slf4j.",
    "cpw.mods.",
    "net.fabricmc.loader.",
    "org.spongepowered.asm.",
    "org.quiltmc.loader.",
    "net.neoforged.fml.",
    "net.minecraftforge.fml.",
];

fn stack_class(line: &str) -> Option<&str> {
    static STACK: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^\s*(?:\[[^\]\r\n]+\]\s*)*(?::\s*)?(?:at\s+(?:[^\s()/]*/)*(?P<method>[\w.$<>]+)\(|Caused by:\s*(?:[^\s:/]*/)*(?P<cause>[\w.$]+))")
            .expect("stack frame regex")
    });
    let captures = STACK.captures(line)?;
    if let Some(method) = captures.name("method") {
        return method.as_str().rsplit_once('.').map(|(class, _)| class);
    }
    captures.name("cause").map(|cause| cause.as_str())
}

struct Source {
    path: PathBuf,
    tail: bool,
    native: bool,
}

fn instance_metadata(root: &Path, relative: &Path, dir: bool) -> io::Result<Option<Metadata>> {
    let mut path = root.to_owned();
    let mut parts = relative.components().peekable();
    while let Some(std::path::Component::Normal(part)) = parts.next() {
        path.push(part);
        let meta = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        if is_link(&meta) {
            return Ok(None);
        }
        if parts.peek().is_none() {
            return Ok((if dir { meta.is_dir() } else { meta.is_file() }).then_some(meta));
        }
        if !meta.is_dir() {
            return Ok(None);
        }
    }
    Ok(None)
}

fn open_instance_file(root: &Path, relative: &Path) -> io::Result<Option<File>> {
    let Some(_before) = instance_metadata(root, relative, false)? else {
        return Ok(None);
    };
    let path = root.join(relative);
    let mut options = File::options();
    options.read(true);
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(bundle::read_flags());
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x00200000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    let file = match options.open(&path) {
        Ok(file) => file,
        Err(error)
            if error.kind() == io::ErrorKind::NotFound
                || instance_metadata(root, relative, false)?.is_none() =>
        {
            return Ok(None)
        }
        Err(error) => return Err(error),
    };
    let after = file.metadata()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if (_before.dev(), _before.ino()) != (after.dev(), after.ino()) {
            return Ok(None);
        }
    }
    if !after.is_file() || is_link(&after) || instance_metadata(root, relative, false)?.is_none() {
        return Ok(None);
    }
    match path.canonicalize() {
        Ok(real) if real == path => Ok(Some(file)),
        Ok(_) => Ok(None),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn recent_files(
    root: &Path,
    dirs: &[&str],
    limit: usize,
    filter: impl Fn(&str) -> bool,
) -> io::Result<Vec<PathBuf>> {
    let mut latest = Vec::new();
    for dir in dirs {
        let dir = Path::new(dir);
        if !dir.as_os_str().is_empty() && instance_metadata(root, dir, true)?.is_none() {
            continue;
        }
        let entries = match fs::read_dir(root.join(dir)) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            result => result?,
        };
        for entry in entries {
            let relative = dir.join(entry?.file_name());
            if !relative
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(&filter)
            {
                continue;
            }
            if let Some(meta) = instance_metadata(root, &relative, false)? {
                latest.push((meta.modified().unwrap_or(SystemTime::UNIX_EPOCH), relative));
                latest.sort_unstable();
                if latest.len() > limit {
                    latest.remove(0);
                }
            }
        }
    }
    Ok(latest.into_iter().rev().map(|(_, path)| path).collect())
}

fn sources(
    root: &Path,
    run_id: Option<&str>,
    reports: usize,
    native: usize,
) -> DmcResult<Vec<Source>> {
    let mut sources = Vec::new();
    for (dirs, count, native) in [
        (&["crash-reports"][..], reports, false),
        (&["", "logs"][..], native, true),
    ] {
        let paths = recent_files(root, dirs, count, |name| {
            if native {
                name.starts_with("hs_err_pid") && name.ends_with(".log")
            } else {
                name.ends_with(".txt")
            }
        })?;
        sources.extend(paths.into_iter().map(|path| Source {
            path,
            tail: false,
            native,
        }));
    }
    sources.push(Source {
        path: "logs/latest.log".into(),
        tail: true,
        native: false,
    });
    if let Some(id) = run_id {
        validate_id(id).map_err(|_| DmcError::invalid_params("Invalid crash evidence run_id"))?;
        sources.push(Source {
            path: Path::new(".dmc/game_logs").join(format!("{id}.log")),
            tail: true,
            native: false,
        });
    }
    Ok(sources)
}

#[cfg(test)]
mod tests;
