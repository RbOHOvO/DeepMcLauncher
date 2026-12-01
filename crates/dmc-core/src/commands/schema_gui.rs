//! 前端 GUI 专属扩展指令的强类型入参定义与 JSON Schema 模型。
//!
//! 统一覆盖系统磁盘与回收区、镜像与代理凭据、三类完整登录（离线/微软双模式/外置皮肤站）、
//! MC 核心与加载器安装、Java 动态匹配与落盘、市场详情与单包 Mod 事务安装的参数结构。

use std::path::PathBuf;

use schemars::JsonSchema;
use serde::Deserialize;

use crate::mc::modpack::ModpackExportFormat;
use crate::mc::ScriptPlatform;
use crate::types::{LoaderKind, TargetArch};

const fn default_true() -> bool {
    true
}

/// 回收区按配额与保留期淘汰的可选参数（未传字段默认沿用 `TRASH_MAX_BYTES` 与 `TRASH_MAX_AGE_SECS`）。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct TrashEvictParams {
    /// 允许保留的最大回收区总字节数（默认 2 GiB）。
    pub(super) max_bytes: Option<u64>,
    /// 单条回收记录的最长保留秒数（默认 14 天）。
    pub(super) max_age_secs: Option<i64>,
}

/// 动态启用或禁用指定下载镜像源的入参（关闭 BMCLAPI 时立即取消该源在途连接并切回官方源）。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct SetMirrorEnabled {
    /// 镜像源唯一标识（如 `"bmclapi"` 或 `"mojang"`）。
    pub(super) mirror_id: String,
    /// 目标启用状态。
    pub(super) enabled: bool,
}

/// 加密保存网络代理账号密码的入参（L2 确认门禁保护，密码全程不回显）。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct SetProxyCredentials {
    /// 存储在 `credentials.enc` 中的凭据键名（如 `"proxy:default"`）。
    pub(super) cred_key: String,
    /// 代理认证用户名。
    pub(super) username: String,
    /// 代理认证密码（进入处理器即注册至全局 `Redactor`，绝不出现在响应或错误文本中）。
    pub(super) password: String,
}

/// 微软正版 PKCE 本机回环浏览器登录参数。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct MicrosoftBrowserLoginParams {
    /// 可选显式指定的微软 Azure 应用 `Client ID`（省略则读取环境变量 `DMC_MS_CLIENT_ID`）。
    pub(super) client_id: Option<String>,
    /// 登录成功后是否将该账号设为全局默认账号。
    #[serde(default)]
    pub(super) set_as_default: bool,
}

/// 启动 8 位微软设备码登录会话的参数。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct StartMicrosoftDeviceParams {
    /// 可选显式指定的微软 Azure 应用 `Client ID`（省略则读取环境变量 `DMC_MS_CLIENT_ID`）。
    pub(super) client_id: Option<String>,
}

/// 轮询并消费已暂存微软设备码会话、完成换票落盘的参数。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct PollMicrosoftDeviceParams {
    /// `auth.start_microsoft_device` 返回的内存会话句柄 ID（不暴露原始敏感 `device_code`）。
    pub(super) device_handle_id: String,
    /// 登录成功后是否将该账号设为全局默认账号。
    #[serde(default)]
    pub(super) set_as_default: bool,
}

/// 解析 `authlib-injector:yggdrasil-server:...` 拖拽快捷链接并可选执行 ALI 探测的参数。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ParseYggdrasilShortcut {
    /// 拖拽链接（`authlib-injector:yggdrasil-server:...`）或皮肤站 HTTPS 地址。
    #[serde(alias = "url")]
    pub(super) shortcut_url: String,
    /// 是否联网执行最多 5 跳的 ALI 头探测并预取皮肤站元数据（默认仅做离线解码校验）。
    #[serde(default)]
    pub(super) discover: bool,
}

/// 外置皮肤站（Yggdrasil / `authlib-injector`）账密登录参数。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct YggdrasilLoginParams {
    /// 皮肤站地址或 `authlib-injector:yggdrasil-server:...` 快捷链接。
    #[serde(alias = "api_url")]
    pub(super) server_url: String,
    /// 用户明确确认的跨源 API 地址，仅接受探测返回的 `resolved_origin` 值。
    pub(super) confirmed_api_origin: Option<String>,
    /// 皮肤站登录邮箱或角色名。
    pub(super) username: String,
    /// 登录密码（仅用于本次请求并即时注册到 `Redactor`，绝不持久化明文）。
    pub(super) password: String,
    /// 一账多角色场景下指定要绑定的角色 UUID（单角色账号可省略）。
    pub(super) profile_id: Option<String>,
    /// 登录成功后是否将该账号设为全局默认账号。
    #[serde(default)]
    pub(super) set_as_default: bool,
}

/// 拉取 Mojang 官方版本清单的参数。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ListMcVersions {
    /// 是否包含快照版与远古测试版（`false` 时仅返回正式 `release` 版本）。
    #[serde(default)]
    pub(super) include_snapshots: bool,
    /// 为 `true` 时绕过本地缓存强制从远端拉取最新清单。
    #[serde(default)]
    pub(super) force_refresh: bool,
}

/// 查询指定 Minecraft 版本可用模组加载器版本列表的参数。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ListLoaderVersions {
    /// 目标 Minecraft 版本号（如 `"1.21.1"`、`"26.1"`）。
    pub(super) mc_version: String,
    /// 目标模组加载器类型。
    pub(super) loader: LoaderKind,
    /// 为 `true` 时绕过本地缓存强制拉取最新构建列表。
    #[serde(default)]
    pub(super) force_refresh: bool,
}

/// 安装正式实例缺失客户端核心、依赖库与资源文件至共享池的参数。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct InstallInstanceParams {
    /// 目标正式实例 ID。
    #[serde(alias = "id")]
    pub(super) instance_id: String,
    /// 是否一并校验补齐散列游戏资源对象（默认开启）。
    #[serde(default = "default_true")]
    pub(super) download_assets: bool,
}

/// 导出独立启动脚本的目标脚本平台枚举。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(super) enum ScriptTarget {
    /// macOS / Linux POSIX Shell 脚本（`.sh`）。
    #[serde(alias = "sh", alias = "posix")]
    PosixSh,
    /// Windows 批处理脚本（`.bat` / `.cmd`）。
    #[serde(alias = "bat", alias = "cmd", alias = "windows")]
    WindowsBat,
}

impl From<ScriptTarget> for ScriptPlatform {
    fn from(value: ScriptTarget) -> Self {
        match value {
            ScriptTarget::PosixSh => Self::PosixSh,
            ScriptTarget::WindowsBat => Self::WindowsBat,
        }
    }
}

/// 预览或落盘导出脱敏启动脚本的参数（传 `output_path` 时触发 L3 极危桌面审批）。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ExportScriptParams {
    /// 目标正式实例 ID。
    #[serde(alias = "id")]
    pub(super) instance_id: String,
    /// 可选脚本目标平台（省略时按 `output_path` 后缀或当前宿主机系统自动推导）。
    pub(super) platform: Option<ScriptTarget>,
    /// 可选宿主机绝对输出路径；为空时走 L1 安全脱敏文本预览，非空时强制走 L3 桌面审批防覆写。
    pub(super) output_path: Option<PathBuf>,
}

/// 按 Minecraft 版本动态探测并匹配本机/共享池 Java 的参数。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct MatchJavaParams {
    /// 目标 Minecraft 版本号（如 `"1.18.2"`、`"1.21.1"`、`"26.1"`）。
    pub(super) mc_version: String,
}

/// 自动下载校验并解压受管 Java 运行时至 `<DataRoot>/pool/runtimes/` 的参数。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct InstallJavaParams {
    /// 目标 Java 主版本号（如 `8`、`17`、`21`、`25`）。
    #[serde(alias = "major")]
    pub(super) major_version: u32,
    /// 可选目标 CPU 架构（省略时使用当前宿主机架构；Apple Silicon 旧版可传 `x86_64`）。
    pub(super) arch: Option<TargetArch>,
    /// 可选 Mojang 官方运行时组件名（如 `"java-runtime-delta"`）。
    pub(super) component: Option<String>,
}

/// 查询单个市场项目详情并补全中文译名的参数（支持 Modrinth 与 CurseForge）。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct GetProjectParams {
    /// 项目稳定 ID、slug 或 `cf:<数字ID>`。
    #[serde(alias = "project_id", alias = "slug")]
    pub(super) id_or_slug: String,
    /// 可选来源平台（`"modrinth"` / `"curseforge"`；省略时按 `cf:` 前缀自动识别）。
    #[serde(default, alias = "provider")]
    pub(super) source: Option<String>,
}

/// 列出单个市场项目可用发布版本的参数（支持 Modrinth 与 CurseForge）。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ListProjectVersionsParams {
    /// 项目稳定 ID、slug 或 `cf:<数字ID>`。
    #[serde(alias = "project_id", alias = "slug")]
    pub(super) id_or_slug: String,
    /// 可选来源平台（`"modrinth"` / `"curseforge"`；省略时按 `cf:` 前缀自动识别）。
    #[serde(default, alias = "provider")]
    pub(super) source: Option<String>,
    /// 可选模组加载器过滤列表。
    #[serde(default)]
    pub(super) loaders: Vec<LoaderKind>,
    /// 可选 Minecraft 游戏版本过滤列表。
    #[serde(default)]
    pub(super) game_versions: Vec<String>,
}

/// 加密保存或清除 CurseForge API Key 的参数（传空或 `null` 表示清除）。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct SetCurseForgeApiKeyParams {
    /// 原始 CurseForge API Key（进入核心立即登记至全局脱敏器，绝不回显明文）。
    #[serde(default)]
    pub(super) api_key: Option<String>,
}

/// 单包 Mod 校验下载与 5 步事务安装参数（支持 Modrinth / CurseForge 与正式实例或隔离副本）。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct InstallModParams {
    /// 目标正式实例 ID（若同时提供 `clone_id`，会强验该副本归属于此实例）。
    #[serde(alias = "id")]
    pub(super) instance_id: String,
    /// 可选物理隔离测试副本 ID；非空时仅写入副本目录且不改动正式实例。
    #[serde(default)]
    pub(super) clone_id: Option<String>,
    /// 可选来源平台（`"modrinth"` / `"curseforge"`；省略时按 `cf:` 前缀自动识别）。
    #[serde(default, alias = "provider")]
    pub(super) source: Option<String>,
    /// 项目 ID、slug 或 `cf:<数字ID>`（与 `version_id` 搭配使用，或省略 `version_id` 选兼容最新主文件）。
    #[serde(default, alias = "project_id", alias = "slug")]
    pub(super) project_id_or_slug: Option<String>,
    /// 可选指定的发布版本 / CurseForge 文件 ID。
    #[serde(default)]
    pub(super) version_id: Option<String>,
    /// 直接下载链接（HTTPS 或本机回环地址，须同时提供 `file_name` 与至少一种期望哈希）。
    #[serde(default)]
    pub(super) download_url: Option<String>,
    /// 目标 Mod 文件名（须以 `.jar` 结尾且不含路径分隔符）。
    #[serde(default)]
    pub(super) file_name: Option<String>,
    /// 期望的 64 位十六进制 SHA-256 指纹。
    #[serde(default, alias = "sha256")]
    pub(super) expected_sha256: Option<String>,
    /// 期望的 40 位十六进制 SHA-1 指纹。
    #[serde(default, alias = "sha1")]
    pub(super) expected_sha1: Option<String>,
    /// 期望的 128 位十六进制 SHA-512 指纹。
    #[serde(default, alias = "sha512")]
    pub(super) expected_sha512: Option<String>,
}

/// 统一市场资源安装参数（支持 Modrinth / CurseForge 的模组、资源包、光影包、数据包与整合包）。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct InstallContentParams {
    /// 目标正式实例 ID（安装整合包新建独立版本时可省略）。
    #[serde(default, alias = "id")]
    pub(super) instance_id: Option<String>,
    /// 可选物理隔离测试副本 ID（仅对非整合包生效）。
    #[serde(default)]
    pub(super) clone_id: Option<String>,
    /// 来源平台（`"modrinth"` / `"curseforge"`；省略时按 `cf:` 前缀自动识别）。
    #[serde(default, alias = "provider")]
    pub(super) source: Option<String>,
    /// 资源类型（`"mod"` / `"resourcepack"` / `"shader"` / `"datapack"` / `"modpack"`）。
    #[serde(alias = "project_type")]
    pub(super) content_kind: String,
    /// 项目稳定 ID、slug 或 `cf:<数字ID>`。
    #[serde(alias = "project_id", alias = "slug")]
    pub(super) project_id_or_slug: String,
    /// 可选指定的发布版本 / CurseForge 文件 ID。
    #[serde(default)]
    pub(super) version_id: Option<String>,
    /// 安装整合包时的可选自定义版本展示名。
    #[serde(default)]
    pub(super) name: Option<String>,
    /// 安装整合包后是否自动补齐游戏核心与加载器（默认 `true`）。
    #[serde(default = "default_true")]
    pub(super) install_core: bool,
}

/// 从本地整合包（`.mrpack` / `.zip`）导入并新建独立版本的参数（读取宿主机路径受 L3 审批保护）。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ImportModpackParams {
    /// 本地整合包宿主机路径。
    #[serde(alias = "path")]
    pub(super) archive_path: PathBuf,
    /// 可选自定义版本展示名（省略时沿用整合包清单名称）。
    #[serde(default)]
    pub(super) name: Option<String>,
    /// 导入后是否自动补齐该版本所需的游戏核心、加载器与资源文件（默认 `true`）。
    #[serde(default = "default_true")]
    pub(super) install_core: bool,
}

/// 变更已安装版本的模组加载器（支持原版补装、升级加载器或退回原版）的参数。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ChangeLoaderParams {
    /// 目标正式实例 ID。
    #[serde(alias = "id")]
    pub(super) instance_id: String,
    /// 目标模组加载器类型。
    pub(super) loader: LoaderKind,
    /// 目标加载器版本（原版留空）。
    #[serde(default)]
    pub(super) loader_version: String,
    /// 变更后是否立即补齐该加载器依赖与安装处理器（默认 `true`）。
    #[serde(default = "default_true")]
    pub(super) install_core: bool,
}

/// 将已安装版本导出为标准整合包（`.mrpack` 或 MCBBS `.zip`）的参数（写宿主机路径受 L3 审批保护）。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ExportModpackParams {
    /// 目标正式实例 ID。
    #[serde(alias = "id")]
    pub(super) instance_id: String,
    /// 宿主机目标归档路径（支持 `~/` 开头自动展开）。
    #[serde(alias = "path")]
    pub(super) output_path: PathBuf,
    /// 导出格式（`mrpack` 或 `zip`）。
    pub(super) format: ModpackExportFormat,
    /// 可选整合包展示名（省略时使用实例名称）。
    #[serde(default)]
    pub(super) name: Option<String>,
    /// 可选整合包版本号（默认 `1.0.0`）。
    #[serde(default)]
    pub(super) version: Option<String>,
    /// 可选整合包简介。
    #[serde(default)]
    pub(super) summary: Option<String>,
    /// 可选作者名称。
    #[serde(default)]
    pub(super) author: Option<String>,
    /// 是否包含资源包（默认 `true`）。
    #[serde(default = "default_true")]
    pub(super) include_resourcepacks: bool,
    /// 是否包含光影包（默认 `true`）。
    #[serde(default = "default_true")]
    pub(super) include_shaderpacks: bool,
    /// 是否包含游戏设置 `options.txt`（默认 `true`）。
    #[serde(default = "default_true")]
    pub(super) include_options: bool,
    /// 是否包含世界存档（默认 `false`）。
    #[serde(default)]
    pub(super) include_saves: bool,
}
