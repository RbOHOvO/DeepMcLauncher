//! 从同一份指令清单生成分派表与递归按键排序的参数 Schema。

use std::path::PathBuf;

use schemars::{schema_for, JsonSchema};
use serde::de::{value::MapDeserializer, DeserializeOwned};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{json, Value};

use super::handlers_preflight::preflight;
use super::{
    handlers::*, handlers_accounts::*, handlers_community::*, handlers_config::*,
    handlers_content::*, handlers_crash::*, handlers_external_mc::*, handlers_gui::*,
    handlers_install::*, handlers_local_import::*, handlers_m3::*, handlers_search::*,
    handlers_shortcut::*, handlers_update::*, handlers_verify::*, handlers_workspace::*,
    schema_extra::*, schema_gui::*, Invocation,
};
use crate::content::preflight::PreflightRequest;
use crate::content::search::ContentSearchRequest;
use crate::mc::{clones::CloneApplyRequest, InstanceSubdirKind};
use crate::{CommandSchemaMap, DmcError, DmcResult};

pub(super) use super::schema_extra::{
    ConfigUpdate, CreateInstance, OfflineAccount, UpdateInstance,
};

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
        let params = decode::<$params>(&$ctx.request.params)?;
        $handler($ctx, params).await
    }};
    ($ctx:ident, $params:ty => $handler:ident / $clone_params:ty => $clone_handler:ident) => {{
        let args = &$ctx.request.params;
        if args.get("clone_id").is_some_and(|id| !id.is_null()) {
            let params = decode::<$clone_params>(args)?;
            $clone_handler($ctx, params).await
        } else {
            // 正式实例处理器拒绝未知字段；跳过显式 null 的 clone_id，保留其他字段供校验。
            let fields = args.as_object().expect("已验证参数是对象").iter()
                .filter(|(key, _)| key.as_str() != "clone_id")
                .map(|(key, value)| (key.as_str(), value));
            let params = decode::<$params>(MapDeserializer::new(fields))?;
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
    "app.check_update", "检查启动器新版本并返回当前平台安装包与运行中延期状态", "safe", true, CheckUpdateParams => check_update;
    "app.status", "读取应用能力快照", "safe", true, Empty => status;
    "artifact.read", "读取当前会话内的脱敏产物", "safe", false, ReadArtifact => read_artifact;
    "auth.create_offline", "创建离线账号（可选自定义 UUID 与 PNG Data URL 皮肤）", "safe", true, OfflineAccount => create_offline;
    "auth.list", "列出账号和默认账号", "safe", true, Empty => list_accounts;
    "auth.login_microsoft_browser", "微软正版 PKCE 浏览器回环登录", "safe", true, MicrosoftBrowserLoginParams => login_microsoft_browser;
    "auth.login_yggdrasil", "外置皮肤站账密登录", "safe", true, YggdrasilLoginParams => login_yggdrasil;
    "auth.parse_yggdrasil_shortcut", "解析皮肤站拖拽快捷链接并可选探测元数据", "safe", true, ParseYggdrasilShortcut => parse_yggdrasil_shortcut;
    "auth.poll_microsoft_device", "轮询微软设备码授权并完成正版登录", "safe", true, PollMicrosoftDeviceParams => poll_microsoft_device;
    "auth.prepare_yggdrasil_injector", "校验并补齐外置皮肤站登录组件", "safe", true, Empty => prepare_yggdrasil_injector;
    "auth.remove", "移除账号及对应加密凭据", "safe", true, AccountId => remove_account;
    "auth.set_default", "设置默认账号", "safe", true, AccountId => set_default;
    "auth.start_microsoft_device", "申请 8 位微软设备验证码", "safe", true, StartMicrosoftDeviceParams => start_microsoft_device;
    "auth.yggdrasil_presets", "列出内置皮肤站预设", "safe", true, Empty => yggdrasil_presets;
    "config.get", "读取全局配置", "safe", true, Empty => get_config;
    "config.schema", "导出全局配置 Schema", "safe", true, Empty => config_schema;
    "config.set_mirror_enabled", "热启用或禁用指定下载镜像源", "safe", true, SetMirrorEnabled => set_mirror_enabled;
    "config.set_proxy_credentials", "加密保存网络代理账密，需要 L2 确认", "confirm", true, SetProxyCredentials => set_proxy_credentials;
    "config.update", "更新全局配置，修改代理需 L2 确认，切换数据根目录需要 L3 审批", "dynamic", true, ConfigUpdate => update_config;
    "content.curseforge_key_status", "查询 CurseForge API Key 加密配置状态", "safe", true, Empty => curseforge_key_status;
    "content.get_project", "获取市场项目详情与中文百科信息", "safe", true, GetProjectParams => get_project;
    "content.import_local", "从宿主机路径导入本地模组/资源包/光影包，需要 L3 审批", "critical", false, ImportLocalContentParams => import_local_content;
    "content.install", "校验下载并安装市场模组、资源包、光影包、数据包或整合包", "safe", true, InstallContentParams => install_content;
    "content.list_versions", "列出市场项目兼容发布版本", "safe", true, ListProjectVersionsParams => list_project_versions;
    "content.search", "聚合搜索 Modrinth / CurseForge(含 MCIM) / BBSMC 市场与中文词典", "safe", true, ContentSearchRequest => search;
    "content.search_mcmod", "联网查询 MC百科（mcmod.cn）解析中文整合包与模组原名、别名和条目页", "safe", true, SearchMcmodParams => search_mcmod;
    "content.search_zh", "搜索本地中文模组词典", "safe", true, SearchZh => search_zh;
    "content.set_curseforge_api_key", "加密保存或清除 CurseForge API Key", "safe", true, SetCurseForgeApiKeyParams => set_curseforge_api_key;
    "crash.analyze", "离线分析游戏崩溃", "safe", true, CrashAnalyze => analyze_crash / CloneCrash => analyze_clone_crash;
    "crash.export_bundle", "导出脱敏崩溃包到指定宿主机路径", "critical", false, CrashExport => export_crash;
    "instance.apply_clone", "将所选副本变更应用到正式版本", "safe", true, CloneApplyRequest => apply_clone;
    "instance.clone", "创建物理隔离测试副本", "safe", true, InstanceId => create_clone;
    "instance.create", "创建版本，配置钩子需要 L2 确认", "dynamic", true, CreateInstance => create_instance;
    "instance.create_shortcut", "在桌面或指定目录创建快捷启动脚本，需要 L3 审批", "critical", false, CreateShortcutParams => create_shortcut;
    "instance.delete", "永久删除正式版本", "critical", false, InstanceId => delete_instance;
    "instance.diff_clone", "对比副本、基线和正式版本", "safe", true, CloneId => diff_clone;
    "instance.discard_clone", "销毁闲置测试副本", "safe", true, CloneId => discard_clone;
    "instance.export", "导出版本为标准整合包（.mrpack / .zip），写宿主机路径需要 L3 审批", "critical", false, ExportModpackParams => export_instance;
    "instance.get", "读取版本配置", "safe", true, InstanceId => get_instance;
    "instance.import", "从本地整合包导入并创建独立版本，读取宿主机路径需要 L3 审批", "critical", false, ImportModpackParams => import_instance;
    "instance.import_external_mc", "从外部 .minecraft 目录迁移版本并创建独立版本，需要 L3 审批", "critical", false, ImportExternalMcParams => import_external_mc;
    "instance.import_url", "从 HTTPS 整合包直链（.mrpack/.zip）下载并自动新建独立版本", "safe", true, ImportUrlParams => import_url;
    "instance.list", "列出版本", "safe", true, Empty => list_instances;
    "instance.scan_downloads", "扫描 ~/Downloads（可选 ~/Desktop）中已下载的整合包归档并返回可直接导入的波浪号路径", "safe", true, ScanDownloadsParams => scan_downloads;
    "instance.scan_external_mc", "扫描外部 .minecraft 目录中的已有版本与隔离状态，读取宿主机路径需要 L3 审批", "critical", false, ScanExternalMcParams => scan_external_mc;
    "instance.update", "更新版本配置，修改钩子需要 L2 确认", "dynamic", true, UpdateInstance => update_instance;
    "jar.inspect", "体检版本的模组和嵌套 JAR", "safe", true, Inspect => inspect / CloneInspect => inspect_clone;
    "java.install", "自动下载校验并安装 Java 运行时至共享池", "safe", true, InstallJavaParams => install_java;
    "java.list", "列出本机可用的 Java 运行时", "safe", true, Empty => list_java;
    "java.match", "按 Minecraft 版本匹配推荐 Java 与 Rosetta 状态", "safe", true, MatchJavaParams => match_java;
    "java.scan", "扫描本机 Java 运行时", "safe", true, Empty => scan_java;
    "log.read", "读取已脱敏的运行日志尾段", "safe", true, LogRead => read_log;
    "mc.change_loader", "变更已安装版本的模组加载器并补齐对应依赖，自定义 Java 处理器需要 L3 审批", "dynamic", true, ChangeLoaderParams => mc_change_loader;
    "mc.export_script", "导出脱敏启动脚本，写宿主机路径需要 L3 审批", "dynamic", true, ExportScriptParams => mc_export_script;
    "mc.install_instance", "下载校验版本缺失核心、依赖库与资源至共享池，自定义 Java 处理器需要 L3 审批", "dynamic", true, InstallInstanceParams => mc_install_instance;
    "mc.preflight", "离线检查版本的启动配置、模组和日志证据", "safe", true, PreflightRequest => preflight;
    "mc.launch", "启动已安装的游戏，自定义 Java 或 JVM 参数需要 L3 审批", "dynamic", true, Launch => launch;
    "mc.list_active_runs", "读取正式实例与副本的活跃进程快照", "safe", true, Empty => list_active_runs;
    "mc.list_loader_versions", "列出指定 Minecraft 版本的可用模组加载器版本", "safe", true, ListLoaderVersions => mc_list_loader_versions;
    "mc.list_versions", "拉取 Minecraft 版本目录清单", "safe", true, ListMcVersions => mc_list_versions;
    "mc.stop", "停止正在运行的游戏", "safe", true, RunId => stop;
    "mc.subdir", "定位版本内的快捷目录", "safe", true, Subdir => subdir;
    "mc.verify_instance", "全量 SHA-1 校验并自动修复版本核心、依赖库、加载器与资源，自定义 Java 处理器需要 L3 审批", "dynamic", true, VerifyInstanceParams => mc_verify_instance;
    "mod.batch_update", "复核并应用所选模组更新", "safe", true, BatchUpdate => update_mods;
    "mod.install", "校验下载单包模组并按事务安装至正式版本或副本", "safe", true, InstallModParams => install_mod;
    "mod.install_missing_deps", "复核并安装唯一匹配的缺失前置", "safe", true, InstallDeps => install_deps;
    "mod.list", "列出版本模组", "safe", true, InstanceId => list_mods / Target => list_clone_mods;
    "mod.plan_missing_deps", "规划缺失前置", "safe", true, InstanceId => plan_deps;
    "mod.plan_updates", "规划兼容的模组更新", "safe", true, InstanceId => plan_updates;
    "mod.remove", "将模组移入回收区", "safe", true, RemoveMod => remove_mod / CloneRemove => remove_clone_mod;
    "mod.resolve_icons", "异步补全缺失内嵌图标的模组远端图标并写入本地缓存", "safe", false, InstanceId => resolve_mod_icons;
    "mod.toggle", "启用或停用模组", "safe", true, ToggleMod => toggle_mod / CloneToggle => toggle_clone_mod;
    "saves.backup", "备份正式存档", "safe", true, SaveName => backup_save;
    "saves.delete", "永久删除正式存档", "critical", false, SaveName => delete_save;
    "saves.list", "列出版本存档", "safe", true, InstanceId => list_saves;
    "saves.restore", "从备份还原正式存档", "critical", false, RestoreSave => restore_save;
    "snapshot.create", "为版本拍摄手动快照", "safe", true, InstanceId => create_snapshot;
    "snapshot.delete", "删除版本的一份历史配置快照", "safe", true, SnapshotId => delete_snapshot;
    "snapshot.list", "列出版本快照", "safe", true, InstanceId => list_snapshots;
    "snapshot.preflight", "检查快照回滚所需文件", "safe", true, SnapshotId => preflight_rollback;
    "snapshot.recover_pending_op", "恢复版本中断的写事务", "safe", true, InstanceId => recover_pending;
    "snapshot.rollback", "按指定快照回滚版本", "safe", true, Rollback => rollback_snapshot;
    "system.disk_space", "查询宿主机挂载磁盘空间、双根目录与回收区占用", "safe", true, Empty => system_disk_space;
    "system.open_url", "在宿主机默认浏览器中安全打开受检 HTTPS 下载页或项目官网", "safe", true, OpenUrlParams => open_url;
    "trash.evict", "按容量与保留期清理回收区并保护绝版本地模组", "safe", true, TrashEvictParams => trash_evict;
    "trash.list", "列出本地回收区条目与配额上限", "safe", true, Empty => trash_list;
    "workspace.delete", "删除沙盒内的玩家文件", "sandbox", true, WorkspacePath => workspace_delete / CloneWorkspace => clone_delete;
    "workspace.edit", "替换沙盒文件中的唯一匹配文本", "sandbox", true, WorkspaceEdit => workspace_edit / CloneWorkspaceEdit => clone_edit;
    "workspace.list", "列出沙盒目录内容", "sandbox", true, WorkspacePath => workspace_list / CloneWorkspace => clone_list;
    "workspace.read", "分页读取沙盒文本", "sandbox", true, WorkspaceRead => workspace_read / CloneWorkspaceRead => clone_read;
    "workspace.search", "搜索沙盒文本", "sandbox", true, WorkspaceSearch => workspace_search / CloneWorkspaceSearch => clone_search;
    "tasks.list_active", "读取活跃下载、文件任务与安装实例", "safe", true, Empty => list_active_tasks;
    "workspace.write", "写入沙盒文本", "sandbox", true, WorkspaceWrite => workspace_write / CloneWorkspaceWrite => clone_write;
}

/// 递归按键名字典序规范化 JSON 对象，确保 Schema 与签名摘要字节稳定。
pub(super) fn canonical_json(mut value: Value) -> Value {
    value.sort_all_objects();
    value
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

fn decode<'de, T: DeserializeOwned>(
    params: impl Deserializer<'de, Error = serde_json::Error>,
) -> DmcResult<T> {
    T::deserialize(params)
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
/// 账号操作的目标标识。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct AccountId {
    /// 目标账号 ID。
    pub(super) account_id: String,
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
    /// 可选启动后直接进入的单人世界目录名（仅 Minecraft 1.20+ 生效）。
    #[serde(default)]
    pub(super) quick_play_singleplayer: Option<String>,
}
/// 实例下的目标快照。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct SnapshotId {
    pub(super) instance_id: String,
    pub(super) snapshot_id: String,
}
/// 回滚至选定实例快照的请求。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Rollback {
    pub(super) instance_id: String,
    pub(super) snapshot_id: String,
    #[serde(default)]
    pub(super) skip_missing: bool,
    #[serde(default)]
    pub(super) expected_rev: Option<u64>,
}
/// 实例内的单个存档。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct SaveName {
    pub(super) instance_id: String,
    pub(super) save_name: String,
}
/// 从指定宿主机归档还原存档。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct RestoreSave {
    pub(super) instance_id: String,
    pub(super) backup_zip_path: PathBuf,
    #[serde(alias = "save_name")]
    pub(super) target_save_name: String,
}
/// 定位实例内的快捷目录。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Subdir {
    pub(super) instance_id: String,
    pub(super) kind: InstanceSubdirKind,
}
