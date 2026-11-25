//! 按根因确定性排序的离线崩溃规则，以及供界面使用的修复建议。

use std::collections::BTreeMap;
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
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
        static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new($source).expect("crash regex"));
        &*RE
    }};
}
macro_rules! rule {
    ($id:ident, $pattern:expr, $title:literal, $detail:literal, $($kind:ident => $label:literal),+) => {
        Rule { id: $id, marker: pattern!($pattern), title: $title, detail: $detail, actions: &[$(($kind, $label)),+] }
    };
}

const DEPENDENCY_CONTEXT: &str = r"(?im)Missing dependenc(?:y|ies)|ModResolutionException|Unmet dependency listing|Missing or unsupported mandatory dependencies|^.*\brequires\b[^\r\n]*(?:\r?\n[ \t]*Currently,\s+[\w.-]+\s+is)?[^\r\n]*\b(?:which is missing|but (?:only|none|it is|you have|there is)|not installed)\b.*$";

static RULES: LazyLock<[Rule; 15]> = LazyLock::new(|| {
    [
        rule!(JavaVersionMismatch, r"(?i)UnsupportedClassVersionError|class file version\s+\d+\.0\b",
        "Java 版本不匹配", "当前 Java 无法加载此类文件，请按游戏版本清单自动匹配 Java。", AutoSelectJava => "一键切回自动匹配 Java"),
        rule!(HeapOom, r"(?i)OutOfMemoryError:\s*Java heap space",
        "Java 堆内存不足", "游戏分配的堆空间不足，可在设备剩余内存允许时提高上限。", IncreaseHeap => "一键调大内存"),
        rule!(MetaspaceOrDirectOom, r"(?i)OutOfMemoryError:\s*(?:Metaspace|Direct buffer memory|Cannot reserve \d+ bytes of direct buffer memory)|\bDirect buffer memory\b",
        "JVM 元空间或直接内存不足", "请检查 JVM 的元空间与直接内存限制，以及光影或重型 Mod 的内存使用。", TuneJvmArguments => "调整 JVM 参数"),
        rule!(MacOsThreadOrArchMismatch, r"(?im)^.*(?:-XstartOnFirstThread|NSInternalInconsistencyException|Cocoa|first thread|UnsatisfiedLinkError|wrong architecture).*$",
        "macOS 启动环境不匹配", "请按日志中的首线程或原生库架构提示调整启动环境。", AddFirstThreadArgument => "补上 macOS 首线程参数"),
        rule!(SaveSessionLocked, r"(?i)SessionLockException|already locked \(possibly by other Minecraft instance\)",
        "存档被占用", "另一个游戏进程可能仍在使用该存档，请关闭重复窗口后重试。", CloseDuplicateGame => "关闭重复游戏窗口"),
        rule!(DuplicateModId, r"(?i)Duplicate mod IDs?|Found duplicate mods|Mod IDs must be unique",
        "重复安装了同一 Mod", "请核对冲突的 Mod 文件和版本，再禁用较旧副本。", DisableOlderMod => "一键禁用较旧版本"),
        rule!(LoaderOrMcTooOld, DEPENDENCY_CONTEXT,
        "Minecraft 或加载器版本不满足依赖", "请按依赖要求升级加载器，或更换适配当前 Minecraft 的 Mod。", UpgradeLoader => "一键升级加载器"),
        rule!(MissingDependency, DEPENDENCY_CONTEXT,
        "Mod 前置缺失或不兼容", "请核对所需 Mod 和版本，只有唯一匹配时才可自动补齐。", InstallMissingDependency => "0 AI 一键补齐缺失前置"),
        rule!(CorruptedJar, r"(?i)ZipException|Invalid CEN header|End of central directory|zip END header not found",
        "JAR 压缩结构损坏", "文件可能下载不完整，请确认涉事 JAR 后移入回收区并重新下载。", TrashAndRedownload => "移入回收区并重下"),
        rule!(BrokenConfigSyntax, r"(?i)ParsingException|JsonSyntaxException|com\.electronwill\.nightconfig|ConfigLoadingException",
        "配置文件语法错误", "请检查涉事配置文件，或从版本快照恢复。", OpenConfig => "打开配置文件", RestoreSnapshot => "回滚快照"),
        rule!(GpuOrOpenGlError, r"(?im)GLFW error 65542|(?:^\s*WGL\s*$|\bWGL\s*:|\bWGL\b[^\n]*(?:fail|error|unsupported))|Pixel format not accelerated|OpenGL[^\n]*(?:driver[^\n]*(?:does not|doesn't|unsupported)|(?:initiali[sz]|context)[^\n]*(?:fail|error|unable|cannot|could not|not supported))|(?:fail(?:ed|ure)?|unable|cannot|could not)[^\n]*(?:initiali[sz]|creat)[^\n]*OpenGL",
        "显卡驱动或 OpenGL 初始化失败", "请更新显卡驱动，并在双显卡设备上尝试为 Java 指定独立显卡。", UpdateGpuDriver => "更新驱动或切换独显"),
        rule!(NativeJvmCrash, r"(?i)A fatal error has been detected by the Java Runtime Environment|EXCEPTION_ACCESS_VIOLATION|\bSIGSEGV\b|Problematic frame:",
        "JVM 原生崩溃", "请检查异常帧里的原生库及对应驱动版本。", CheckNativeDriver => "检查原生库与驱动"),
        rule!(TickingEntityOrBlock, r"(?i)\bTicking (?:block )?entity\b",
        "存档实体或方块实体更新失败", "请核对实体和坐标，优先从存档备份恢复。", RestoreSaveBackup => "从存档备份恢复"),
        rule!(MixinConflict, r"(?i)MixinApplyError|InvalidMixinException|MixinTransformerError",
        "Mixin 注入冲突", "请检查注入来源和目标类所属 Mod 的兼容性。", CheckModCompatibility => "检查 Mixin 兼容性"),
        rule!(MissingClassOrMethod, r"(?i)ClassNotFoundException|NoClassDefFoundError|NoSuchMethodError|IncompatibleClassChangeError",
        "类或方法签名不兼容", "请检查前置库及调用方版本是否兼容。", CheckModCompatibility => "检查前置与 Mod 版本"),
    ]
});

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
                let context = if matches!(rule.id, CorruptedJar | BrokenConfigSyntax) {
                    path_context(text, rule.marker)
                } else {
                    text
                };
                (
                    matching_lines(text, rule.marker).collect(),
                    extract(rule.id, context),
                )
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
    let actions = if rule.id == MacOsThreadOrArchMismatch && extracted.contains_key("architecture")
    {
        &[(UseRosettaJava, "检查 Rosetta 2 与 x86_64 Java")][..]
    } else {
        rule.actions
    };
    let summary_zh = extracted.get("required_java_major").map_or_else(
        || rule.title.to_owned(),
        |java| format!("此类文件需要 Java {java} 或更高版本。"),
    );
    Some(CrashFinding {
        rule_id: rule.id,
        title: rule.title.to_owned(),
        summary_zh,
        detail_zh: rule.detail.to_owned(),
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

fn matching_lines<'a>(text: &'a str, marker: &'a Regex) -> impl Iterator<Item = &'a str> {
    text.lines().filter(|line| marker.is_match(line)).take(4)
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
        MacOsThreadOrArchMismatch => architecture(text) || pattern!(r"(?im)NSInternalInconsistencyException|Cocoa[^\n]*(?:fail|thread|error)|(?:first|main) thread[^\n]*(?:macOS|-XstartOnFirstThread)|(?:missing|require|must|pass|add|specify|use|without|needs?)[^\n]*-XstartOnFirstThread|-XstartOnFirstThread[^\n]*(?:required|missing|necessary|needed)").is_match(text),
        _ => rule.marker.is_match(text),
    }
}

fn architecture(text: &str) -> bool {
    text.contains("UnsatisfiedLinkError") && pattern!(r"(?i)wrong architecture").is_match(text)
}

fn loader_id(id: &str) -> bool {
    matches!(
        id,
        "minecraft" | "fabricloader" | "fabric-loader" | "neoforge" | "forge" | "quilt_loader"
    )
}

fn dependency_matches<'a>(rule: &Rule, text: &'a str) -> (Vec<&'a str>, BTreeMap<String, String>) {
    if !rule.marker.is_match(text) {
        return (Vec::new(), BTreeMap::new());
    }
    let mut specific = Vec::new();
    let mut extracted = BTreeMap::new();
    let mut found_target = false;
    for line in text.lines() {
        let captures = pattern!(r#"(?i)\brequires\s+(?:(?P<version>[^\r\n]+?)\s+of\s+)?(?:mod\s+)?['"][^'"]+['"]\s*\((?P<mod_id>[\w.-]+)\)|\brequires\s+(?P<u_version>any\s+version|version\s+[^\r\n]+?)\s+of\s+(?:mod\s+)?['"]?(?P<u_id>[\w.-]+)['"]?|\bmod id:\s*['"]?(?P<forge_id>[\w.-]+)|\b(?:missing dependency:?|requires)\s+(?:mod\s+)?['"]?(?P<plain_id>[\w.-]+)['"]?(?:[\s:@]+(?:version\s+)?(?P<plain_version>(?:[~^<>=]+\s*)?\d[\w.*+-]*(?:\.[\w.*+-]+)*(?:\s+or\s+(?:above|later))?|\[\s*\d[^\]]*\]))?"#).captures(line);
        let Some(captures) = captures else { continue };
        let Some(target) = ["mod_id", "u_id", "forge_id", "plain_id"]
            .into_iter()
            .find_map(|key| captures.name(key).map(|m| m.as_str()))
            .filter(|id| {
                ![
                    "any", "at", "is", "listing", "missing", "mod", "of", "or", "version",
                ]
                .contains(&id.to_ascii_lowercase().as_str())
            })
        else {
            continue;
        };
        let target_is_loader = loader_id(&target.to_ascii_lowercase());
        found_target = true;
        if target_is_loader != (rule.id == LoaderOrMcTooOld) {
            continue;
        }
        extracted
            .entry("mod_id".to_owned())
            .or_insert_with(|| target.to_owned());
        if extracted.get("mod_id").is_some_and(|first| first == target) {
            let range = pattern!(r#"(?i)\bExpected range:\s*['"]([^'"]+)['"]"#).captures(line);
            if let Some(v) = ["version", "u_version", "plain_version"]
                .into_iter()
                .find_map(|k| captures.name(k).map(|m| m.as_str()))
                .or_else(|| range.as_ref().and_then(|m| m.get(1).map(|g| g.as_str())))
            {
                extracted
                    .entry("version_requirement".to_owned())
                    .or_insert_with(|| v.trim().to_owned());
            }
        }
        specific.push(line);
        if specific.len() == 4 {
            break;
        }
    }
    if rule.id == MissingDependency && (!specific.is_empty() || !found_target) {
        specific.extend(matching_lines(text, rule.marker));
    }
    (specific, extracted)
}

fn path_context<'a>(text: &'a str, marker: &Regex) -> &'a str {
    let at = marker.find(text).expect("matched rule").start();
    let start = text[..at]
        .rmatch_indices('\n')
        .nth(1)
        .map_or(0, |(pos, _)| pos + 1);
    let end = text[at..]
        .match_indices('\n')
        .nth(1)
        .map_or(text.len(), |(pos, _)| at + pos);
    &text[start..end]
}

fn extract(id: CrashRuleId, text: &str) -> BTreeMap<String, String> {
    let re = match id {
        JavaVersionMismatch => pattern!(r"(?i)class file version\s+(?P<class_major>\d+)\.0\b"),
        DuplicateModId => pattern!(
            r#"(?im)Duplicate mod IDs?[:\s]+['"]?(?P<mod_id>[\w.-]+)|(?P<jar>[\w.+-]+\.jar)\b"#
        ),
        CorruptedJar => pattern!(r"(?i)(?P<jar>[\w.+-]+\.jar)\b"),
        MixinConflict => pattern!(
            r#"(?i)(?P<mixin_source>[\w.$+-]+\.mixins?\.json(?::[\w.$]+)?)|mixins?\s+(?P<mixin_class>[\w.$]+)\s+from mod\s+(?P<mixin_mod>[\w.-]+)|(?:->|\btarget(?: class)?[ :]+|\b(?:failed applying|during apply)[^\n]*?\bto\s+)\s*(?P<target_class>[\w.$/]+)"#
        ),
        MissingClassOrMethod => pattern!(
            r#"(?i)(?:ClassNotFoundException|NoClassDefFoundError|NoSuchMethodError|IncompatibleClassChangeError):\s*['"]?(?P<symbol>[^\r\n'"]+)"#
        ),
        TickingEntityOrBlock => pattern!(
            r"(?im)^[ \t]*(?:Entity Type|Block Type|Name|Block):\s*(?P<entity>[^\r\n]+)|(?:Block location:\s*(?:World:\s*)?|Entity's Exact location:\s*)\(?(?P<coordinates>-?\d+(?:\.\d+)?\s*,\s*-?\d+(?:\.\d+)?\s*,\s*-?\d+(?:\.\d+)?)"
        ),
        BrokenConfigSyntax => pattern!(
            r#"(?im)["'](?P<quoted_path>[^"'\r\n]+?\.(?:toml|json))["']|(?P<config_path>(?:<USER_HOME>|[A-Z]:)?(?:[^\s"'<>|:=,;()]+[/\\])*[^\s"'<>|:=,;()]+\.(?:toml|json))\b"#
        ),
        NativeJvmCrash => pattern!(
            r"(?im)Problematic frame:[^\r\n]*\r?\n(?:[# \t]*)[^\r\n]*?\[(?:[^\]\r\n]*[/\\])?(?P<native_library>[\w.+-]+\.(?:dll|dylib|so)(?:\.\d+)*)"
        ),
        MacOsThreadOrArchMismatch if architecture(text) => {
            return BTreeMap::from([("architecture".to_owned(), "wrong architecture".to_owned())])
        }
        _ => return BTreeMap::new(),
    };
    let mut values = BTreeMap::new();
    for captures in re.captures_iter(text).take(12) {
        for key in re.capture_names().flatten() {
            if let Some(value) = captures.name(key) {
                let (key, value) = match key {
                    "quoted_path" => ("config_path", value.as_str().to_owned()),
                    "coordinates" => {
                        let parts: Vec<_> = value.as_str().split(',').map(str::trim).collect();
                        (key, format!("({})", parts.join(", ")))
                    }
                    _ => (key, value.as_str().trim().to_owned()),
                };
                let key = if key == "jar" && values.get("jar").is_some_and(|first| *first != value)
                {
                    "second_jar"
                } else {
                    key
                };
                values.entry(key.to_owned()).or_insert(value);
            }
        }
    }
    if let Some(java) = values
        .get("class_major")
        .and_then(|value| value.parse::<u32>().ok())
        .and_then(|major| major.checked_sub(44))
        .filter(|major| *major > 0)
    {
        values.insert("required_java_major".to_owned(), java.to_string());
    }
    values
}
