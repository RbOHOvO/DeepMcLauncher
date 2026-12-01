//! 用有序规则表检查已脱敏的崩溃来源，将去重证据与可执行建议汇总为诊断项。

#[path = "rules_catalog.rs"]
mod catalog;
#[path = "rules_extract.rs"]
mod extract_mod;

use self::catalog::RULES;
use std::collections::BTreeMap;

use regex::Regex;
use serde::{Deserialize, Serialize};

use self::extract_mod::{dependency_matches, extract, path_context};

/// 离线规则的稳定标识，按根因确定性排序。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CrashRuleId {
    /// Java 类文件版本不兼容。
    JavaVersionMismatch,
    /// Java 堆内存不足。
    HeapOom,
    /// JVM 元空间或直接内存不足。
    MetaspaceOrDirectOom,
    /// macOS 首线程参数缺失或原生库架构不匹配。
    MacOsThreadOrArchMismatch,
    /// 存档会话已被占用。
    SaveSessionLocked,
    /// 重复安装了同一 Mod。
    DuplicateModId,
    /// Minecraft 或加载器版本不满足依赖。
    LoaderOrMcTooOld,
    /// 前置 Mod 缺失或版本不满足要求。
    MissingDependency,
    /// JAR 压缩结构损坏。
    CorruptedJar,
    /// 配置文件无法解析。
    BrokenConfigSyntax,
    /// 图形驱动或 OpenGL 初始化失败。
    GpuOrOpenGlError,
    /// JVM 发生原生崩溃。
    NativeJvmCrash,
    /// 实体或方块实体更新期间崩溃。
    TickingEntityOrBlock,
    /// Mixin 注入或转换失败。
    MixinConflict,
    /// 类、方法或二进制接口不兼容。
    MissingClassOrMethod,
}

/// 界面可以展示的处理入口。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SuggestedActionKind {
    /// 调高 Java 堆内存上限。
    IncreaseHeap,
    /// 检查或调整 JVM 参数。
    TuneJvmArguments,
    /// 恢复由游戏清单自动选择 Java。
    AutoSelectJava,
    /// 仅在找到唯一候选时由体检流程安装前置。
    InstallMissingDependency,
    /// 检查并升级加载器或匹配 Minecraft 版本。
    UpgradeLoader,
    /// 确认版本后禁用旧 Mod。
    DisableOlderMod,
    /// 将损坏文件移入回收区后重新下载。
    TrashAndRedownload,
    /// 检查冲突 Mod 的版本及兼容性。
    CheckModCompatibility,
    /// 更新显卡驱动或指定独立显卡。
    UpdateGpuDriver,
    /// 补上 macOS JVM 首线程参数。
    AddFirstThreadArgument,
    /// 检查 Rosetta 2 和 x86_64 Java。
    UseRosettaJava,
    /// 关闭占用存档的游戏。
    CloseDuplicateGame,
    /// 从备份恢复存档。
    RestoreSaveBackup,
    /// 查看配置文件。
    OpenConfig,
    /// 从版本快照恢复配置。
    RestoreSnapshot,
    /// 检查异常帧中的原生库和驱动。
    CheckNativeDriver,
}

/// 一项操作建议。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SuggestedAction {
    /// 供调用方选择对应入口的类型。
    pub kind: SuggestedActionKind,
    /// 界面按钮或指引文案。
    pub label_zh: String,
}

/// 单条规则的中文结论及可核对的证据。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrashFinding {
    /// 命中的规则标识。
    pub rule_id: CrashRuleId,
    /// 诊断标题。
    pub title: String,
    /// 根因摘要。
    pub summary_zh: String,
    /// 处理说明。
    pub detail_zh: String,
    /// 支持结论的日志行。
    pub evidence: Vec<String>,
    /// 对应操作与指引。
    pub suggested_actions: Vec<SuggestedAction>,
    /// 从证据提取的结构化信息。
    pub extracted: BTreeMap<String, String>,
}

use CrashRuleId::*;
use SuggestedActionKind::*;
struct Rule {
    id: CrashRuleId,
    marker: &'static Regex,
    title: &'static str,
    detail: &'static str,
    actions: &'static [(SuggestedActionKind, &'static str)],
}

macro_rules! pattern {
    ($source:expr) => {{
        static RE: std::sync::LazyLock<regex::Regex> =
            std::sync::LazyLock::new(|| regex::Regex::new($source).expect("crash regex"));
        &*RE
    }};
}
pub(super) use pattern;
/// 已脱敏的单个证据来源。
pub(super) struct Evidence {
    /// 完整捕获窗口中的文本。
    pub(super) text: String,
    /// 此来源是否为 JVM 写出的原生崩溃文件。
    pub(super) native_report: bool,
}

/// 按确定性顺序运行规则并合并各来源的证据。
pub(super) fn evaluate(sources: &[Evidence]) -> Vec<CrashFinding> {
    RULES
        .iter()
        .filter_map(|rule| evaluate_rule(rule, sources))
        .collect()
}

fn evaluate_rule(rule: &Rule, sources: &[Evidence]) -> Option<CrashFinding> {
    let mut evidence = Vec::new();
    let mut extracted = BTreeMap::new();
    for source in sources {
        let text = source.text.as_str();
        let (matches, captures) = match rule.id {
            MissingDependency | LoaderOrMcTooOld => dependency_matches(rule, text),
            _ if !detected(rule, source) => continue,
            _ => {
                let lines: Vec<_> = matching_lines_for(rule.id, text, rule.marker).collect();
                if rule.id == MissingClassOrMethod && lines.is_empty() {
                    continue;
                }
                let owned_filtered;
                let context = if matches!(rule.id, CorruptedJar | BrokenConfigSyntax) {
                    path_context(text, rule.marker)
                } else if rule.id == MissingClassOrMethod {
                    owned_filtered = lines.join("\n");
                    owned_filtered.as_str()
                } else {
                    text
                };
                (lines, extract(rule.id, context))
            }
        };
        for line in matches.into_iter().map(str::trim) {
            if evidence.len() == 4 {
                break;
            }
            if !line.is_empty() && !evidence.iter().any(|known| known == line) {
                evidence.push(line.to_owned());
            }
        }
        for (key, value) in captures {
            extracted.entry(key).or_insert(value);
        }
    }
    if evidence.is_empty() {
        return None;
    }
    let actions = if rule.id == MacOsThreadOrArchMismatch && extracted.contains_key("jna_compat") {
        &[(CheckNativeDriver, "重试启动以自动升级 macOS JNA 5.14.0")][..]
    } else if rule.id == MacOsThreadOrArchMismatch && extracted.contains_key("architecture") {
        &[(UseRosettaJava, "检查 Rosetta 2 与 x86_64 Java")][..]
    } else {
        rule.actions
    };
    let summary_zh = if extracted.contains_key("jna_compat") {
        "macOS 旧版 JNA (<= 5.12.1) 触发 dispatch.c:74 原生断言崩溃。".to_owned()
    } else {
        extracted.get("required_java_major").map_or_else(
            || rule.title.to_owned(),
            |java| format!("此类文件需要 Java {java} 或更高版本。"),
        )
    };
    let detail_zh = if extracted.contains_key("jna_compat") {
        concat!(
            "MC 1.17–1.20.4 自带的 JNA 5.8–5.12 在现代 macOS 上会因 snprintf 截断断言崩溃；",
            "DeepMinecraft 启动时会自动切换为官方 JNA 5.14.0 修复，请重试启动或核对联网补齐。"
        )
        .to_owned()
    } else {
        rule.detail.to_owned()
    };
    Some(CrashFinding {
        rule_id: rule.id,
        title: rule.title.to_owned(),
        summary_zh,
        detail_zh,
        evidence,
        suggested_actions: actions
            .iter()
            .map(|&(kind, label)| SuggestedAction {
                kind,
                label_zh: label.to_owned(),
            })
            .collect(),
        extracted,
    })
}

pub(super) fn matching_lines_for<'a>(
    id: CrashRuleId,
    text: &'a str,
    marker: &'a Regex,
) -> impl Iterator<Item = &'a str> {
    text.lines()
        .filter(move |line| {
            marker.is_match(line)
                && (id != MissingClassOrMethod || !is_benign_mixin_class_warn(line))
        })
        .take(4)
}

fn is_benign_mixin_class_warn(line: &str) -> bool {
    line.contains("/WARN]") && line.contains("[mixin") && line.contains("Error loading class:")
}

fn detected(rule: &Rule, source: &Evidence) -> bool {
    let text = source.text.as_str();
    match rule.id {
        NativeJvmCrash => {
            (source.native_report && rule.marker.is_match(text))
                || text.contains("A fatal error has been detected by the Java Runtime Environment")
                || (text.contains("Problematic frame:")
                    && pattern!(r"\b(?:EXCEPTION_ACCESS_VIOLATION|SIGSEGV)\b").is_match(text))
        }
        MacOsThreadOrArchMismatch => {
            is_macos_jna_abort(text)
                || architecture(text)
                || pattern!(concat!(
                        r"(?im)NSInternalInconsistencyException|Cocoa[^\n]*(?:fail|thread|error)",
                        r"|(?:first|main) thread[^\n]*(?:macOS|-XstartOnFirstThread)",
                        r"|(?:missing|require|must|pass|add|specify|use|without|needs?)[^\n]*-XstartOnFirstThread",
                        r"|-XstartOnFirstThread[^\n]*(?:required|missing|necessary|needed)",
                    ))
                    .is_match(text)
        }
        // 具体证据由 matching_lines_for 过滤普通 Mixin 警告。
        _ => rule.marker.is_match(text),
    }
}

pub(super) fn is_macos_jna_abort(text: &str) -> bool {
    pattern!(r"(?i)snprintf\(\)\s*output\s*has\s*been\s*truncated|function\s+LOAD_ERROR[^\r\n]*dispatch\.c")
        .is_match(text)
}

pub(super) fn architecture(text: &str) -> bool {
    text.contains("UnsatisfiedLinkError") && pattern!(r"(?i)wrong architecture").is_match(text)
}

pub(super) fn loader_id(id: &str) -> bool {
    matches!(
        id,
        "minecraft" | "fabricloader" | "fabric-loader" | "neoforge" | "forge" | "quilt_loader"
    )
}
