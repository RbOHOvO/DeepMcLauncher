//! 扩展指令参数 Schema 定义（与 `schema.rs` / `schema_gui.rs` 分拆以保持单文件 <= 400 行）。

use std::path::PathBuf;

use schemars::JsonSchema;
use serde::Deserialize;

use crate::mc::InstanceSubdirKind;
use crate::{
    GameSpec, HooksSpec, InstanceAccountSpec, InstanceConfig, JavaMode, LauncherBehavior,
    LoaderKind, MemoryMode, MirrorSettings, RuntimeSpec, UiSettings,
};

const fn default_true() -> bool {
    true
}

pub(super) fn present<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

/// 创建离线账号的参数（支持可选自定义 UUID 与 PNG Data URL 皮肤）。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct OfflineAccount {
    /// 离线玩家名。
    pub(super) username: String,
    /// 可选玩家 UUID。
    pub(super) custom_uuid: Option<String>,
    /// 可选离线皮肤 PNG Data URL（`data:image/png;base64,...`，解码后不超过 128 KiB）。
    #[serde(default)]
    pub(super) skin_url: Option<String>,
    /// 登录后是否选为全局默认。
    #[serde(default)]
    pub(super) set_as_default: bool,
}

/// 全局配置增量补丁（显式排除 `accounts`/`default_account_id`/`ai_profiles`，防止越权批量覆写）。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ConfigUpdate {
    /// 可选的新数据目录，显式空值恢复默认目录。
    #[serde(default, deserialize_with = "present")]
    pub(super) data_root: Option<Option<PathBuf>>,
    /// 新的镜像开关及优先级。
    pub(super) mirrors: Option<MirrorSettings>,
    /// 新的全局网络设置。
    pub(super) network: Option<super::network_patch::NetworkConfigPatch>,
    /// 是否启用可选 AI 工作台。
    pub(super) ai_enabled: Option<bool>,
    /// 全局默认 JVM 最大堆内存（MiB，0 表示按本机内存自动分配）。
    pub(super) default_memory_mb: Option<u32>,
    /// 可选自定义微软 OAuth Client ID，显式空值恢复默认/环境变量注入。
    #[serde(default, deserialize_with = "present")]
    pub(super) ms_client_id: Option<Option<String>>,
    /// 可选自定义启动器更新源 JSON 地址，显式空值恢复默认 GitHub Releases。
    #[serde(default, deserialize_with = "present")]
    pub(super) update_feed_url: Option<Option<String>>,
    /// 新的窗口及界面设置。
    pub(super) ui: Option<UiSettings>,
}

/// 支持简写、完整配置及兼容封装的实例创建请求。
#[derive(Deserialize, JsonSchema)]
#[serde(untagged)]
pub(super) enum CreateInstance {
    /// 兼容的外层配置对象。
    Wrapped(WrappedInstance),
    /// 完整实例配置。
    Full(InstanceConfig),
    /// 简写创建字段。
    Basic(BasicInstance),
}

/// 封装在 config 字段中的完整配置。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct WrappedInstance {
    /// 完整实例配置。
    pub(super) config: InstanceConfig,
}

/// 通过常用字段创建实例的简写配置。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct BasicInstance {
    /// 新实例 ID。
    #[serde(alias = "instance_id")]
    pub(super) id: String,
    /// 界面显示名称。
    pub(super) name: String,
    /// Minecraft 游戏版本。
    pub(super) mc_version: String,
    /// 模组加载器类型。
    pub(super) loader: Option<LoaderKind>,
    /// 选定的加载器版本。
    #[serde(default)]
    pub(super) loader_version: String,
    /// 启动前及退出后的命令钩子。
    #[serde(default)]
    pub(super) hooks: HooksSpec,
}

/// 对运行设置的字段级增量补丁（仅覆写显式提供的字段，避免局部改内存时静默清空已有自定义 Java/JVM 参数）。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct RuntimePatch {
    pub(super) java_mode: Option<JavaMode>,
    pub(super) java_path: Option<String>,
    pub(super) memory_mode: Option<MemoryMode>,
    pub(super) max_memory_mb: Option<u32>,
    pub(super) extra_jvm_args: Option<Vec<String>>,
    pub(super) window_width: Option<u32>,
    pub(super) window_height: Option<u32>,
    pub(super) fullscreen: Option<bool>,
    pub(super) window_title: Option<String>,
    pub(super) quick_play_server: Option<String>,
    pub(super) launcher_behavior: Option<LauncherBehavior>,
}

impl RuntimePatch {
    /// 基于现有 `RuntimeSpec` 按字段合并非空增量补丁。
    pub(super) fn apply_to(self, current: &RuntimeSpec) -> RuntimeSpec {
        RuntimeSpec {
            java_mode: self.java_mode.unwrap_or(current.java_mode),
            java_path: self.java_path.unwrap_or_else(|| current.java_path.clone()),
            memory_mode: self.memory_mode.unwrap_or(current.memory_mode),
            max_memory_mb: self.max_memory_mb.unwrap_or(current.max_memory_mb),
            extra_jvm_args: self
                .extra_jvm_args
                .unwrap_or_else(|| current.extra_jvm_args.clone()),
            window_width: self.window_width.unwrap_or(current.window_width),
            window_height: self.window_height.unwrap_or(current.window_height),
            fullscreen: self.fullscreen.unwrap_or(current.fullscreen),
            window_title: self
                .window_title
                .unwrap_or_else(|| current.window_title.clone()),
            quick_play_server: self
                .quick_play_server
                .unwrap_or_else(|| current.quick_play_server.clone()),
            launcher_behavior: self.launcher_behavior.unwrap_or(current.launcher_behavior),
        }
    }

    fn from_full(rt: RuntimeSpec) -> Self {
        Self {
            java_mode: Some(rt.java_mode),
            java_path: Some(rt.java_path),
            memory_mode: Some(rt.memory_mode),
            max_memory_mb: Some(rt.max_memory_mb),
            extra_jvm_args: Some(rt.extra_jvm_args),
            window_width: Some(rt.window_width),
            window_height: Some(rt.window_height),
            fullscreen: Some(rt.fullscreen),
            window_title: Some(rt.window_title),
            quick_play_server: Some(rt.quick_play_server),
            launcher_behavior: Some(rt.launcher_behavior),
        }
    }
}

/// 对正式实例的增量更新。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct InstancePatch {
    /// 目标实例 ID。
    #[serde(alias = "id")]
    pub(super) instance_id: String,
    /// 界面显示名称。
    pub(super) name: Option<String>,
    /// 存放实例的分组。
    pub(super) group: Option<String>,
    /// 是否收藏实例。
    pub(super) starred: Option<bool>,
    /// 用于界面显示的图标。
    pub(super) icon: Option<String>,
    /// 版本与加载器配置。
    pub(super) game: Option<GameSpec>,
    /// Java 及启动设置的字段级增量补丁。
    pub(super) runtime: Option<RuntimePatch>,
    /// 启动所用账号的覆盖配置。
    pub(super) account: Option<InstanceAccountSpec>,
    /// 启动前及退出后的命令钩子。
    pub(super) hooks: Option<HooksSpec>,
    /// 可选的预期实例修订号。
    pub(super) mutation_rev: Option<u64>,
}

/// 支持增量字段及完整配置的实例更新请求。
#[derive(Deserialize, JsonSchema)]
#[serde(untagged)]
pub(super) enum UpdateInstance {
    /// 兼容的外层配置对象。
    Wrapped(WrappedInstance),
    /// 完整实例配置。
    Full(InstanceConfig),
    /// 逐字段的增量补丁。
    Patch(InstancePatch),
}

impl UpdateInstance {
    /// 归一化请求为逐字段更新。
    pub(super) fn into_patch(self) -> InstancePatch {
        let config = match self {
            Self::Wrapped(p) => p.config,
            Self::Full(p) => p,
            Self::Patch(p) => return p,
        };
        InstancePatch {
            instance_id: config.id,
            name: Some(config.name),
            group: Some(config.group),
            starred: Some(config.starred),
            icon: Some(config.icon),
            game: Some(config.game),
            runtime: Some(RuntimePatch::from_full(config.runtime)),
            account: Some(config.account),
            hooks: Some(config.hooks),
            mutation_rev: Some(config.mutation_rev),
        }
    }
}

/// 从显式宿主机路径导入本地 `.jar` / `.zip` 内容的请求参数（受 L3 审批保护）。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ImportLocalContentParams {
    /// 目标正式实例 ID。
    #[serde(alias = "id")]
    pub(super) instance_id: String,
    /// 导入目标类型（`mods` / `resource_packs` / `shader_packs`）。
    pub(super) kind: InstanceSubdirKind,
    /// 宿主机本地源文件路径列表（支持 `~/` 开头自动展开）。
    pub(super) paths: Vec<PathBuf>,
}

/// 扫描外部 `.minecraft` 目录中已有版本的请求参数（受 L3 审批保护）。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ScanExternalMcParams {
    /// 外部 `.minecraft` 根目录或单个版本目录路径（支持 `"__default__"`、`~/`、`%APPDATA%`、`%USERPROFILE%` 展开）。
    #[serde(alias = "path")]
    pub(super) mc_dir: PathBuf,
}

/// 从外部 `.minecraft` 迁移版本并创建独立版本的请求参数（受 L3 审批保护）。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ImportExternalMcParams {
    /// 外部 `.minecraft` 根目录或单个版本目录路径（支持 `"__default__"`、`~/`、`%APPDATA%`、`%USERPROFILE%` 展开）。
    #[serde(alias = "path")]
    pub(super) mc_dir: PathBuf,
    /// 要迁移的外部版本目录名。
    pub(super) version_id: String,
    /// 可选的新版本展示名（省略时沿用 `version_id`）。
    #[serde(default)]
    pub(super) name: Option<String>,
    /// 是否一并复制世界存档（默认 `false`）。
    #[serde(default)]
    pub(super) include_saves: bool,
    /// 迁移完成后是否立即下载补齐核心、依赖库与资源文件（默认 `true`）。
    #[serde(default = "default_true")]
    pub(super) install_core: bool,
}

/// 校验并自动修复实例核心、依赖库、加载器与资源完整性的参数。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct VerifyInstanceParams {
    /// 目标正式实例 ID。
    #[serde(alias = "id")]
    pub(super) instance_id: String,
    /// 是否同时校验并修复散列游戏资源对象（默认 `true`）。
    #[serde(default = "default_true")]
    pub(super) download_assets: bool,
}

/// 在桌面或指定目录创建版本快捷启动脚本的参数（写宿主机路径受 L3 审批保护）。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct CreateShortcutParams {
    /// 目标正式实例 ID。
    #[serde(alias = "id")]
    pub(super) instance_id: String,
    /// 可选输出目录（省略时默认为 `~/Desktop`）。
    #[serde(default)]
    pub(super) target_dir: Option<PathBuf>,
    /// 可选快捷方式展示文件名（省略时沿用实例名称）。
    #[serde(default, alias = "name")]
    pub(super) shortcut_name: Option<String>,
}

/// 检查启动器新版本的参数（可选覆盖更新源 JSON 地址）。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct CheckUpdateParams {
    /// 可选显式更新源地址（HTTPS 或本机回环 HTTP）。
    #[serde(default)]
    pub(super) feed_url: Option<String>,
}

fn default_workspace_lines() -> usize {
    200
}

fn default_workspace_max_files() -> usize {
    1000
}

/// 实例内工作区相对路径。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct WorkspacePath {
    #[serde(alias = "id")]
    pub(super) instance_id: String,
    #[serde(alias = "path")]
    pub(super) rel_path: String,
}

/// 工作区文本读取窗口。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct WorkspaceRead {
    #[serde(alias = "id")]
    pub(super) instance_id: String,
    #[serde(alias = "path")]
    pub(super) rel_path: String,
    #[serde(default)]
    pub(super) offset_line: usize,
    #[serde(default = "default_workspace_lines")]
    pub(super) limit_lines: usize,
    pub(super) max_bytes: Option<u64>,
}

/// 工作区文本替换内容。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct WorkspaceWrite {
    #[serde(alias = "id")]
    pub(super) instance_id: String,
    #[serde(alias = "path")]
    pub(super) rel_path: String,
    pub(super) text: String,
    #[serde(default)]
    pub(super) expected_sha256: Option<String>,
    #[serde(default)]
    pub(super) expected_absent: bool,
}

/// 工作区唯一文本替换。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct WorkspaceEdit {
    #[serde(alias = "id")]
    pub(super) instance_id: String,
    #[serde(alias = "path")]
    pub(super) rel_path: String,
    pub(super) old: String,
    pub(super) new: String,
}

/// 工作区搜索与资源边界。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct WorkspaceSearch {
    #[serde(alias = "id")]
    pub(super) instance_id: String,
    #[serde(alias = "path")]
    pub(super) rel_path: String,
    pub(super) query: String,
    #[serde(default)]
    pub(super) case_insensitive: bool,
    #[serde(default = "default_workspace_max_files")]
    pub(super) max_files: usize,
    #[serde(default = "default_workspace_lines")]
    pub(super) max_hits: usize,
}
