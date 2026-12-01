//! 存放 15 条离线崩溃规则。声明顺序决定同时命中时的展示优先级。
//! 正则在进程内只编译一次，规则判定与结构化证据提取由父模块执行。

use super::{pattern, CrashRuleId::*, Rule, SuggestedActionKind::*};
use std::sync::LazyLock;

const DEPENDENCY_CONTEXT: &str = concat!(
    r"(?im)Missing dependenc(?:y|ies)|ModResolutionException|Unmet dependency listing",
    r"|Missing or unsupported mandatory dependencies|^.*\brequires\b[^\r\n]*",
    r"(?:\r?\n[ \t]*Currently,\s+[\w.-]+\s+is)?[^\r\n]*",
    r"\b(?:which is missing|but (?:only|none|it is|you have|there is)|not installed)\b.*$",
);

pub(super) static RULES: LazyLock<[Rule; 15]> = LazyLock::new(|| {
    let dependency_marker = pattern!(DEPENDENCY_CONTEXT);
    [
        // 类文件版本异常会阻断类加载。用 class major 推算所需 Java，引导按清单重选运行时。
        Rule {
            id: JavaVersionMismatch,
            marker: pattern!(r"(?i)UnsupportedClassVersionError|class file version\s+\d+\.0\b"),
            title: "Java 版本不匹配",
            detail: "当前 Java 无法加载此类文件，请按游戏版本清单自动匹配 Java。",
            actions: &[(AutoSelectJava, "一键切回自动匹配 Java")],
        },
        // 只有 JVM 明报 Java heap space 时才建议提高游戏堆上限。
        Rule {
            id: HeapOom,
            marker: pattern!(r"(?i)OutOfMemoryError:\s*Java heap space"),
            title: "Java 堆内存不足",
            detail: "游戏分配的堆空间不足，可在设备剩余内存允许时提高上限。",
            actions: &[(IncreaseHeap, "一键调大内存")],
        },
        // Metaspace 和 Direct buffer 异常消耗堆外内存，应分别检查相应 JVM 限制。
        Rule {
            id: MetaspaceOrDirectOom,
            marker: pattern!(concat!(
                r"(?i)OutOfMemoryError:\s*(?:Metaspace|Direct buffer memory",
                r"|Cannot reserve \d+ bytes of direct buffer memory)|\bDirect buffer memory\b",
            )),
            title: "JVM 元空间或直接内存不足",
            detail: "请检查 JVM 的元空间与直接内存限制，以及光影或重型 Mod 的内存使用。",
            actions: &[(TuneJvmArguments, "调整 JVM 参数")],
        },
        // 启动在 Cocoa、架构装载或 JNA 断言处失败时，由具体证据选择首线程参数、Rosetta 或 JNA 修复。
        Rule {
            id: MacOsThreadOrArchMismatch,
            marker: pattern!(concat!(
                r"(?im)^.*(?:-XstartOnFirstThread|NSInternalInconsistencyException|Cocoa|first thread",
                r"|UnsatisfiedLinkError|wrong architecture|snprintf\(\)\s*output\s*has\s*been\s*truncated",
                r"|function\s+LOAD_ERROR[^\r\n]*dispatch\.c).*$",
            )),
            title: "macOS 启动环境不匹配",
            detail: "请按日志中的首线程、原生库架构或 JNA 兼容性提示调整启动环境。",
            actions: &[(AddFirstThreadArgument, "补上 macOS 首线程参数")],
        },
        // 打开存档遇会话锁异常时先关闭重复进程，保留原存档及锁文件。
        Rule {
            id: SaveSessionLocked,
            marker: pattern!(
                r"(?i)SessionLockException|already locked \(possibly by other Minecraft instance\)"
            ),
            title: "存档被占用",
            detail: "另一个游戏进程可能仍在使用该存档，请关闭重复窗口后重试。",
            actions: &[(CloseDuplicateGame, "关闭重复游戏窗口")],
        },
        // 加载器报告同一 ID 的多个提供者时，核对文件后禁用旧副本。
        Rule {
            id: DuplicateModId,
            marker: pattern!(r"(?i)Duplicate mod IDs?|Found duplicate mods|Mod IDs must be unique"),
            title: "重复安装了同一 Mod",
            detail: "请核对冲突的 Mod 文件和版本，再禁用较旧副本。",
            actions: &[(DisableOlderMod, "一键禁用较旧版本")],
        },
        // 依赖解析失败且目标属于运行环境时，按要求调整游戏或加载器版本。
        Rule {
            id: LoaderOrMcTooOld,
            marker: dependency_marker,
            title: "Minecraft 或加载器版本不满足依赖",
            detail: "请按依赖要求升级加载器，或更换适配当前 Minecraft 的 Mod。",
            actions: &[(UpgradeLoader, "一键升级加载器")],
        },
        // 依赖解析指向模组时，交给体检查找唯一可安装前置；目标未知时也保留原始证据。
        Rule {
            id: MissingDependency,
            marker: dependency_marker,
            title: "Mod 前置缺失或不兼容",
            detail: "请核对所需 Mod 和版本，只有唯一匹配时才可自动补齐。",
            actions: &[(InstallMissingDependency, "0 AI 一键补齐缺失前置")],
        },
        // ZIP 中央目录或结尾损坏使 JAR 无法读取，应定位文件后移入回收区并重下。
        Rule {
            id: CorruptedJar,
            marker: pattern!(
                r"(?i)ZipException|Invalid CEN header|End of central directory|zip END header not found"
            ),
            title: "JAR 压缩结构损坏",
            detail: "文件可能下载不完整，请确认涉事 JAR 后移入回收区并重新下载。",
            actions: &[(TrashAndRedownload, "移入回收区并重下")],
        },
        // 配置解析器报错时结合附近文件路径，引导检查语法或从快照恢复。
        Rule {
            id: BrokenConfigSyntax,
            marker: pattern!(
                r"(?i)ParsingException|JsonSyntaxException|com\.electronwill\.nightconfig|ConfigLoadingException"
            ),
            title: "配置文件语法错误",
            detail: "请检查涉事配置文件，或从版本快照恢复。",
            actions: &[(OpenConfig, "打开配置文件"), (RestoreSnapshot, "回滚快照")],
        },
        // GLFW、WGL 或 OpenGL 上下文初始化报错时，优先检查驱动及 Java 使用的显卡。
        Rule {
            id: GpuOrOpenGlError,
            marker: pattern!(concat!(
                r"(?im)GLFW error 65542|(?:^\s*WGL\s*$|\bWGL\s*:|\bWGL\b[^\n]*(?:fail|error|unsupported))",
                r"|Pixel format not accelerated|OpenGL[^\n]*(?:driver[^\n]*(?:does not|doesn't|unsupported)",
                r"|(?:initiali[sz]|context)[^\n]*(?:fail|error|unable|cannot|could not|not supported))",
                r"|(?:fail(?:ed|ure)?|unable|cannot|could not)[^\n]*(?:initiali[sz]|creat)[^\n]*OpenGL",
            )),
            title: "显卡驱动或 OpenGL 初始化失败",
            detail: "请更新显卡驱动，并在双显卡设备上尝试为 Java 指定独立显卡。",
            actions: &[(UpdateGpuDriver, "更新驱动或切换独显")],
        },
        // 原生崩溃报告或致命信号与异常帧指向 JVM 进程，按异常帧中的库排查驱动。
        Rule {
            id: NativeJvmCrash,
            marker: pattern!(concat!(
                r"(?i)A fatal error has been detected by the Java Runtime Environment",
                r"|EXCEPTION_ACCESS_VIOLATION|\bSIGSEGV\b|Problematic frame:",
            )),
            title: "JVM 原生崩溃",
            detail: "请检查异常帧里的原生库及对应驱动版本。",
            actions: &[(CheckNativeDriver, "检查原生库与驱动")],
        },
        // 实体 tick 失败时提取实体和坐标，建议从存档备份恢复。
        Rule {
            id: TickingEntityOrBlock,
            marker: pattern!(r"(?i)\bTicking (?:block )?entity\b"),
            title: "存档实体或方块实体更新失败",
            detail: "请核对实体和坐标，优先从存档备份恢复。",
            actions: &[(RestoreSaveBackup, "从存档备份恢复")],
        },
        // Mixin 应用或转换异常指向注入冲突，应核对注入来源与目标 Mod 的兼容性。
        Rule {
            id: MixinConflict,
            marker: pattern!(r"(?i)MixinApplyError|InvalidMixinException|MixinTransformerError"),
            title: "Mixin 注入冲突",
            detail: "请检查注入来源和目标类所属 Mod 的兼容性。",
            actions: &[(CheckModCompatibility, "检查 Mixin 兼容性")],
        },
        // 找不到类、方法或类型签名时检查前置与调用方版本，忽略探测可选类时的 Mixin 警告。
        Rule {
            id: MissingClassOrMethod,
            marker: pattern!(concat!(
                r"(?i)ClassNotFoundException|NoClassDefFoundError",
                r"|NoSuchMethodError|IncompatibleClassChangeError",
            )),
            title: "类或方法签名不兼容",
            detail: "请检查前置库及调用方版本是否兼容。",
            actions: &[(CheckModCompatibility, "检查前置与 Mod 版本")],
        },
    ]
});
