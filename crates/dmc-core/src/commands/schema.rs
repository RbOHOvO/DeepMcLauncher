//! 从同一份指令清单生成分派表与递归按键排序的参数 Schema。

use std::path::PathBuf;

use schemars::{schema_for, JsonSchema};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{json, Value};

use crate::content::search::ContentSearchRequest;
use crate::mc::{clones::CloneApplyRequest, InstanceSubdirKind};
use crate::{
    CommandSchemaMap, DmcError, DmcResult, GameSpec, HooksSpec, InstanceAccountSpec,
    InstanceConfig, LoaderKind, MirrorSettings, NetworkSettings, RuntimeSpec, UiSettings,
};

use super::handlers::*;
use super::handlers_config::*;
use super::handlers_content::*;
use super::handlers_gui::*;
use super::handlers_install::*;
use super::handlers_m3::*;
use super::schema_gui::*;
use super::{canonical_json, Invocation};

macro_rules! commands {
    ($($id:literal, $description:literal, $risk:literal, $offline:literal, $params:ty => $handler:ident $(/ $clone_params:ty => $clone_handler:ident)?;)*) => {
        /// 从注册表解析参数并派发命令。
        pub(super) async fn execute(ctx: Invocation<'_>) -> DmcResult<Value> {
            match ctx.request.command.as_str() {
                $($id => {
                    run!{ctx, $params => $handler $(/ $clone_params => $clone_handler)?}
                })*
                command => Err(unknown(command)),
            }
        }

        /// 导出全部或指定核心命令的确定性 JSON Schema。
        pub fn export_command_schemas(filter: Option<&str>) -> DmcResult<CommandSchemaMap> {
            let mut schemas = CommandSchemaMap::new();
            $(if filter.is_none_or(|command| command == $id) {
                schemas.insert($id.into(), entry::<schema_type!($params $(, $clone_params)?)>($id, $description, $risk, $offline));
            })*
            if let Some(command) = filter.filter(|_| schemas.is_empty()) {
                return Err(unknown(command));
            }
            Ok(schemas)
        }
    };
}

// 保留原有正式实例处理器。显式的空副本标识与省略该字段等效。
macro_rules! run {
    ($ctx:ident, $params:ty => $handler:ident) => {{
        let params = decode::<$params>($ctx.request.params.clone())?;
        $handler($ctx, params).await
    }};
    ($ctx:ident, $params:ty => $handler:ident / $clone_params:ty => $clone_handler:ident) => {{
        let mut args = $ctx.request.params.clone();
        if args.get("clone_id").is_some_and(|id| !id.is_null()) {
            let params = decode::<$clone_params>(args)?;
            $clone_handler($ctx, params).await
        } else {
            args.as_object_mut()
                .expect("已验证参数是对象")
                .remove("clone_id");
            let params = decode::<$params>(args)?;
            $handler($ctx, params).await
        }
    }};
}

macro_rules! schema_type {
    ($params:ty) => {
        $params
    };
    ($params:ty, $clone_params:ty) => {
        $clone_params
    };
}

commands! {
    "app.status", "读取应用能力快照", "safe", true, Empty => status;
    "artifact.read", "读取当前会话内的脱敏产物", "safe", false, ReadArtifact => read_artifact;
    "auth.create_offline", "创建离线账号", "safe", true, OfflineAccount => create_offline;
    "auth.list", "列出账号和默认账号", "safe", true, Empty => list_accounts;
    "auth.login_microsoft_browser", "微软正版 PKCE 浏览器回环登录", "safe", true, MicrosoftBrowserLoginParams => login_microsoft_browser;
    "auth.login_yggdrasil", "外置皮肤站账密登录", "safe", true, YggdrasilLoginParams => login_yggdrasil;
    "auth.parse_yggdrasil_shortcut", "解析皮肤站拖拽快捷链接并可选探测元数据", "safe", true, ParseYggdrasilShortcut => parse_yggdrasil_shortcut;
    "auth.poll_microsoft_device", "轮询微软设备码授权并完成正版登录", "safe", true, PollMicrosoftDeviceParams => poll_microsoft_device;
    "auth.remove", "移除账号及对应加密凭据", "safe", true, AccountId => remove_account;
    "auth.set_default", "设置默认账号", "safe", true, AccountId => set_default;
    "auth.start_microsoft_device", "申请 8 位微软设备验证码", "safe", true, StartMicrosoftDeviceParams => start_microsoft_device;
    "auth.yggdrasil_presets", "列出内置皮肤站预设", "safe", true, Empty => yggdrasil_presets;
    "config.get", "读取全局配置", "safe", true, Empty => get_config;
    "config.schema", "导出全局配置 Schema", "safe", true, Empty => config_schema;
    "config.set_mirror_enabled", "热启用或禁用指定下载镜像源", "safe", true, SetMirrorEnabled => set_mirror_enabled;
    "config.set_proxy_credentials", "加密保存网络代理账密，需要 L2 确认", "confirm", true, SetProxyCredentials => set_proxy_credentials;
    "config.update", "更新全局配置，修改代理需 L2 确认，切换数据根目录需要 L3 审批", "dynamic", true, ConfigUpdate => update_config;
    "content.get_project", "获取市场项目详情与中文百科信息", "safe", true, GetProjectParams => get_project;
    "content.list_versions", "列出市场项目兼容发布版本", "safe", true, ListProjectVersionsParams => list_project_versions;
    "content.search", "聚合搜索市场与中文词典", "safe", true, ContentSearchRequest => search;
    "content.search_zh", "搜索本地中文模组词典", "safe", true, SearchZh => search_zh;
    "crash.analyze", "离线分析游戏崩溃", "safe", true, CrashAnalyze => analyze_crash / CloneCrash => analyze_clone_crash;
    "crash.export_bundle", "导出脱敏崩溃包到指定宿主机路径", "critical", false, CrashExport => export_crash;
    "instance.apply_clone", "将所选副本变更应用到正式实例", "safe", true, CloneApplyRequest => apply_clone;
    "instance.clone", "创建物理隔离测试副本", "safe", true, InstanceId => create_clone;
    "instance.create", "创建实例，配置钩子需要 L2 确认", "dynamic", true, CreateInstance => create_instance;
    "instance.delete", "永久删除正式实例", "critical", false, InstanceId => delete_instance;
    "instance.diff_clone", "对比副本、基线和正式实例", "safe", true, CloneId => diff_clone;
    "instance.discard_clone", "销毁闲置测试副本", "safe", true, CloneId => discard_clone;
    "instance.get", "读取实例配置", "safe", true, InstanceId => get_instance;
    "instance.import", "从本地整合包导入并创建独立版本，读取宿主机路径需要 L3 审批", "critical", false, ImportModpackParams => import_instance;
    "instance.list", "列出实例", "safe", true, Empty => list_instances;
    "instance.update", "更新实例配置，修改钩子需要 L2 确认", "dynamic", true, UpdateInstance => update_instance;
    "jar.inspect", "体检实例的模组和嵌套 JAR", "safe", true, Inspect => inspect / CloneInspect => inspect_clone;
    "java.install", "自动下载校验并安装 Java 运行时至共享池", "safe", true, InstallJavaParams => install_java;
    "java.list", "列出本机可用的 Java 运行时", "safe", true, Empty => list_java;
    "java.match", "按 Minecraft 版本匹配推荐 Java 与 Rosetta 状态", "safe", true, MatchJavaParams => match_java;
    "java.scan", "扫描本机 Java 运行时", "safe", true, Empty => scan_java;
    "log.read", "读取已脱敏的运行日志尾段", "safe", true, LogRead => read_log;
    "mc.export_script", "导出脱敏启动脚本，写宿主机路径需要 L3 审批", "dynamic", true, ExportScriptParams => mc_export_script;
    "mc.install_instance", "下载校验实例缺失核心、依赖库与资源至共享池", "safe", true, InstallInstanceParams => mc_install_instance;
    "mc.launch", "启动已安装的游戏，自定义 Java 或 JVM 参数需要 L3 审批", "dynamic", true, Launch => launch;
    "mc.list_loader_versions", "列出指定 Minecraft 版本的可用模组加载器版本", "safe", true, ListLoaderVersions => mc_list_loader_versions;
    "mc.list_versions", "拉取 Minecraft 版本目录清单", "safe", true, ListMcVersions => mc_list_versions;
    "mc.stop", "停止正在运行的游戏", "safe", true, RunId => stop;
    "mc.subdir", "定位实例内的快捷目录", "safe", true, Subdir => subdir;
    "mod.batch_update", "复核并应用所选模组更新", "safe", true, BatchUpdate => update_mods;
    "mod.install", "校验下载单包模组并按事务安装至正式实例或副本", "safe", true, InstallModParams => install_mod;
    "mod.install_missing_deps", "复核并安装唯一匹配的缺失前置", "safe", true, InstallDeps => install_deps;
    "mod.list", "列出实例模组", "safe", true, InstanceId => list_mods / Target => list_clone_mods;
    "mod.plan_missing_deps", "规划缺失前置", "safe", true, InstanceId => plan_deps;
    "mod.plan_updates", "规划兼容的模组更新", "safe", true, InstanceId => plan_updates;
    "mod.remove", "将模组移入回收区", "safe", true, RemoveMod => remove_mod / CloneRemove => remove_clone_mod;
    "mod.toggle", "启用或停用模组", "safe", true, ToggleMod => toggle_mod / CloneToggle => toggle_clone_mod;
    "saves.backup", "备份正式存档", "safe", true, SaveName => backup_save;
    "saves.delete", "永久删除正式存档", "critical", false, SaveName => delete_save;
    "saves.list", "列出实例存档", "safe", true, InstanceId => list_saves;
    "saves.restore", "从备份还原正式存档", "critical", false, RestoreSave => restore_save;
    "snapshot.create", "为实例拍摄手动快照", "safe", true, InstanceId => create_snapshot;
    "snapshot.delete", "删除实例的一份历史配置快照", "safe", true, SnapshotId => delete_snapshot;
    "snapshot.list", "列出实例快照", "safe", true, InstanceId => list_snapshots;
    "snapshot.preflight", "检查快照回滚所需文件", "safe", true, SnapshotId => preflight_rollback;
    "snapshot.recover_pending_op", "恢复实例中断的写事务", "safe", true, InstanceId => recover_pending;
    "snapshot.rollback", "按指定快照回滚实例", "safe", true, Rollback => rollback_snapshot;
    "system.disk_space", "查询宿主机挂载磁盘空间、双根目录与回收区占用", "safe", true, Empty => system_disk_space;
    "trash.evict", "按容量与保留期清理回收区并保护绝版本地模组", "safe", true, TrashEvictParams => trash_evict;
    "trash.list", "列出本地回收区条目与配额上限", "safe", true, Empty => trash_list;
    "workspace.delete", "删除沙盒内的玩家文件", "sandbox", true, WorkspacePath => workspace_delete / CloneWorkspace => clone_delete;
    "workspace.edit", "替换沙盒文件中的唯一匹配文本", "sandbox", true, WorkspaceEdit => workspace_edit / CloneWorkspaceEdit => clone_edit;
    "workspace.list", "列出沙盒目录内容", "sandbox", true, WorkspacePath => workspace_list / CloneWorkspace => clone_list;
    "workspace.read", "分页读取沙盒文本", "sandbox", true, WorkspaceRead => workspace_read / CloneWorkspaceRead => clone_read;
    "workspace.search", "搜索沙盒文本", "sandbox", true, WorkspaceSearch => workspace_search / CloneWorkspaceSearch => clone_search;
    "workspace.write", "写入沙盒文本", "sandbox", true, WorkspaceWrite => workspace_write / CloneWorkspaceWrite => clone_write;
}

fn entry<T: JsonSchema>(command: &str, description: &str, risk: &str, offline: bool) -> Value {
    canonical_json(json!({
        "command": command,
        "description": description,
        "risk_policy": risk,
        "offline_supported": offline,
        "params_schema": schema_for!(T)
    }))
}

fn decode<T: DeserializeOwned>(params: Value) -> DmcResult<T> {
    serde_json::from_value(params)
        .map_err(|_| DmcError::invalid_params("参数格式错误，请查看 dmc schema。"))
}

fn unknown(command: &str) -> DmcError {
    DmcError::not_found(format!("未知命令 {command}。"))
}

/// 将命令结果转换为统一的 JSON 值。
pub(super) fn result(value: impl Serialize) -> DmcResult<Value> {
    serde_json::to_value(value).map_err(|_| DmcError::internal("无法序列化命令结果。"))
}

/// 无参数命令使用的空对象。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Empty {}
/// 单实例命令的目标标识。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct InstanceId {
    /// 目标实例 ID。
    #[serde(alias = "id")]
    pub(super) instance_id: String,
}
/// 单次启动的运行标识。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct RunId {
    /// 游戏运行 ID。
    pub(super) run_id: String,
}
/// 创建离线账号的参数。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct OfflineAccount {
    /// 离线玩家名。
    pub(super) username: String,
    /// 可选玩家 UUID。
    pub(super) custom_uuid: Option<String>,
    /// 登录后是否选为全局默认。
    #[serde(default)]
    pub(super) set_as_default: bool,
}
/// 账号操作的目标标识。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct AccountId {
    /// 目标账号 ID。
    pub(super) account_id: String,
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
    pub(super) network: Option<NetworkSettings>,
    /// 是否启用可选 AI 工作台。
    pub(super) ai_enabled: Option<bool>,
    /// 新的窗口及界面设置。
    pub(super) ui: Option<UiSettings>,
}

fn present<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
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
    /// Java 及启动设置。
    pub(super) runtime: Option<RuntimeSpec>,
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
            runtime: Some(config.runtime),
            account: Some(config.account),
            hooks: Some(config.hooks),
            mutation_rev: Some(config.mutation_rev),
        }
    }
}
/// 启动正式实例的请求。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Launch {
    /// 目标实例 ID。
    pub(super) instance_id: String,
    /// 是否允许此实例多开。
    #[serde(alias = "force", default)]
    pub(super) force_multi_launch: bool,
}
/// 实例下的目标快照。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct SnapshotId {
    /// 目标实例 ID。
    pub(super) instance_id: String,
    /// 目标快照 ID。
    pub(super) snapshot_id: String,
}
/// 回滚至选定实例快照的请求。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Rollback {
    /// 目标实例 ID。
    pub(super) instance_id: String,
    /// 目标快照 ID。
    pub(super) snapshot_id: String,
    /// 是否跳过快照中已不可用的文件。
    #[serde(default)]
    pub(super) skip_missing: bool,
}
/// 实例内的单个存档。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct SaveName {
    /// 目标实例 ID。
    pub(super) instance_id: String,
    /// 目标存档目录名。
    pub(super) save_name: String,
}
/// 从指定宿主机归档还原存档。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct RestoreSave {
    /// 目标实例 ID。
    pub(super) instance_id: String,
    /// 用户明确选定的备份 ZIP 路径。
    pub(super) backup_zip_path: PathBuf,
    /// 还原后的存档目录名。
    #[serde(alias = "save_name")]
    pub(super) target_save_name: String,
}
/// 定位实例内的快捷目录。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Subdir {
    /// 目标实例 ID。
    pub(super) instance_id: String,
    /// 快捷目录类型。
    pub(super) kind: InstanceSubdirKind,
}
