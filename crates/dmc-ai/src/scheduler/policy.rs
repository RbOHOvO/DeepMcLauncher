//! 启动器全能力 AI 安全策略：黑名单、直连重定向、读写分级与统一 L2/L3 门禁裁决。

use dmc_core::{AppCore, DmcError, DmcResult};
use serde_json::{json, Value};

use super::policy_meta::{
    config_only_changes_data_root, has_non_empty_hooks, has_non_empty_str, touches_custom_jvm,
    touches_hooks_or_custom_jvm,
};
use super::{params::Target, sandbox_gate::evaluate_sandbox_gate, AccessMode};
use crate::tools::FrozenTools;

pub(super) use super::launcher_schema::launcher_schema_payload;
pub(super) use super::policy_meta::summarize_target;

/// 针对单个工具调用的最终安全审批决策。
pub(super) enum GateDecision {
    /// 只读或既有 L1 安全操作，无需弹窗确认。
    Allow,
    /// 副本回写专属对比勾选卡（`instance.apply_clone`）。
    CloneDiff,
    /// 需桌面 L2 确认卡；`auto_edit_exempt` 仅对白名单内的可逆/受管沙盒操作开放。
    ConfirmL2 {
        tool_label: String,
        target_summary: String,
        risk_summary: String,
        auto_edit_exempt: bool,
    },
    /// 显式 L3 极危操作，交由 `CommandDispatcher` 强制弹出 60s 桌面红框审批（`AutoEdit` 绝不豁免）。
    DelegateCoreL3,
}

/// 严禁 AI 调用的指令黑名单（明文密码/API Key 录入、内部审批决议、递归调用，守卫 `INV-03`/`INV-04`）。
pub(super) fn is_ai_denylisted(cmd: &str) -> bool {
    matches!(
        cmd,
        "auth.login_yggdrasil" | "config.set_proxy_credentials" | "content.set_curseforge_api_key"
    ) || cmd.starts_with("ai.")
        || cmd.starts_with("launcher.")
        || dmc_core::is_forbidden_http_command(cmd)
}

/// 具备专属 AI 门禁/撤回/排错不变量的命令，禁止绕过直连工具改经 `launcher.invoke` 间接调用。
pub(super) fn direct_tool_redirect(cmd: &str) -> Option<&'static str> {
    match cmd {
        "instance.apply_clone" => Some("instance__apply_clone"),
        "instance.clone" => Some("instance__clone"),
        "instance.diff_clone" => Some("instance__diff_clone"),
        "instance.discard_clone" => Some("instance__discard_clone"),
        "mc.launch" => Some("mc__launch"),
        "mc.preflight" => Some("mc__preflight"),
        "mod.bisect" => Some("mod__bisect"),
        "artifact.read" => Some("artifact__read"),
        "mod.install" => Some("mod__install"),
        "mod.toggle" => Some("mod__toggle"),
        "mod.remove" => Some("mod__remove"),
        "workspace.edit" => Some("workspace__edit"),
        "log.read" => Some("log__read"),
        "crash.analyze" => Some("crash__analyze"),
        "goal.update" => Some("goal__update"),
        "web.search" => Some("web__search"),
        "web.fetch" => Some("web__fetch"),
        "memory.save" => Some("memory__save"),
        _ => None,
    }
}

/// 若调用为 `launcher.invoke`，解包内部目标命令名与参数对象；否则原样返回。
pub(super) fn effective_command<'a>(
    name: &'a str,
    args: &'a Value,
) -> (&'a str, Option<&'a Value>) {
    if name == "launcher.invoke" {
        let cmd = args.get("command").and_then(Value::as_str).unwrap_or("");
        let params = args.get("params").filter(|v| v.is_object());
        (cmd, params)
    } else {
        (name, Some(args))
    }
}

/// 严格白名单判定只读指令（含动态检查 `mc.export_script` 是否携带 `output_path`）；未知命令默认按写入处理。
pub(super) fn is_read_only_command(cmd: &str, params: Option<&Value>) -> bool {
    match cmd {
        "app.check_update"
        | "app.status"
        | "artifact.read"
        | "auth.list"
        | "auth.parse_yggdrasil_shortcut"
        | "auth.yggdrasil_presets"
        | "config.get"
        | "config.schema"
        | "content.curseforge_key_status"
        | "content.get_project"
        | "content.list_versions"
        | "content.search"
        | "content.search_mcmod"
        | "content.search_zh"
        | "crash.analyze"
        | "goal.update"
        | "instance.diff_clone"
        | "instance.get"
        | "instance.list"
        | "instance.scan_downloads"
        | "jar.inspect"
        | "java.list"
        | "java.match"
        | "java.scan"
        | "launcher.schema"
        | "log.read"
        | "mc.list_loader_versions"
        | "mc.list_versions"
        | "mc.preflight"
        | "mc.subdir"
        | "mod.list"
        | "mod.plan_missing_deps"
        | "mod.plan_updates"
        | "mod.resolve_icons"
        | "saves.list"
        | "snapshot.list"
        | "snapshot.preflight"
        | "system.disk_space"
        | "trash.list"
        | "web.fetch"
        | "web.search"
        | "workspace.list"
        | "workspace.read"
        | "workspace.search" => true,
        "mc.export_script" => !has_non_empty_str(params, "output_path"),
        "mod.bisect" => params.and_then(|p| p["action"].as_str()) == Some("status"),
        _ => false,
    }
}

/// 返回单次工具调用（含 `launcher.invoke` 内部命令与外部 MCP）的真实读写屏障类型。
pub(super) fn effective_access(tools: &FrozenTools, name: &str, args: &Value) -> AccessMode {
    if let Some(binding) = tools.mcp_binding(name) {
        return if binding.server_read_only && binding.read_only {
            AccessMode::ReadOnly
        } else {
            AccessMode::Mutating
        };
    }
    let (cmd, params) = effective_command(name, args);
    if is_read_only_command(cmd, params) {
        AccessMode::ReadOnly
    } else {
        AccessMode::Mutating
    }
}

/// 判定是否为显式宿主机路径或永久删除类 L3 极危指令。
pub(super) fn is_static_l3_command(cmd: &str, params: Option<&Value>) -> bool {
    match cmd {
        "instance.delete"
        | "instance.import"
        | "instance.export"
        | "instance.scan_external_mc"
        | "instance.import_external_mc"
        | "instance.create_shortcut"
        | "content.import_local"
        | "crash.export_bundle"
        | "saves.delete"
        | "saves.restore" => true,
        "mc.export_script" => has_non_empty_str(params, "output_path"),
        _ => false,
    }
}

/// 判定仅在特定条件下（如修改 `data_root`、写宿主机路径或使用自定义 Java/JVM）会触发 L3 的指令。
pub(super) fn is_conditional_l3_command(cmd: &str) -> bool {
    matches!(
        cmd,
        "config.update"
            | "mc.export_script"
            | "mc.launch"
            | "mc.install_instance"
            | "mc.change_loader"
            | "mc.verify_instance"
    )
}

/// 解析目标和实际派发时使用相同的间接调用限制。
pub(super) fn validate_launcher_command(tools: &FrozenTools, cmd: &str) -> DmcResult<()> {
    if cmd.trim().is_empty() {
        return Err(DmcError::invalid_params(
            "launcher.invoke 必须指定非空 command",
        ));
    }
    if is_ai_denylisted(cmd) {
        return Err(DmcError::sandbox_violation(
            "该启动器指令涉及明文凭据或内部审批，禁止由 AI 调用，请在启动器界面手动操作。",
        ));
    }
    if let Some(direct) = direct_tool_redirect(cmd) {
        if tools.parameters(direct).is_none() {
            return Err(DmcError::invalid_params(
                "当前会话未启用该工具，请新建会话。",
            ));
        }
        return Err(DmcError::invalid_params(format!(
            "指令 {cmd} 已作为一等内置工具提供，不能经 launcher.invoke 绕过调用。"
        ))
        .with_hint(format!("请直接调用内置工具 `{direct}`。")));
    }
    Ok(())
}

/// 评估本次工具调用所需的安全门禁（统一覆盖直连工具、`launcher.invoke` 与外部 MCP）。
pub(super) async fn evaluate_gate(
    core: &AppCore,
    tools: &FrozenTools,
    name: &str,
    args: &Value,
    target: &Target,
) -> DmcResult<GateDecision> {
    if let Some(binding) = tools.mcp_binding(name) {
        return Ok(if binding.server_read_only && binding.read_only {
            GateDecision::Allow
        } else {
            GateDecision::ConfirmL2 {
                tool_label: name.to_owned(),
                target_summary: format!("{} / {}", binding.server_name, binding.orig_tool_name),
                risk_summary: "调用外部 MCP 工具".to_owned(),
                auto_edit_exempt: false,
            }
        });
    }
    if matches!(name, "goal.update" | "launcher.schema") {
        return Ok(GateDecision::Allow);
    }
    if name == "instance.apply_clone" {
        return Ok(GateDecision::CloneDiff);
    }

    let (cmd, params_opt) = effective_command(name, args);
    let empty = json!({});
    let params = params_opt.unwrap_or(&empty);

    if name == "launcher.invoke" {
        validate_launcher_command(tools, cmd)?;
    }

    // 针对所有工作区与单模组指令，先通过核心沙盒分级器拦截路径逃逸与正式存档写入。
    if cmd.starts_with("workspace.") || matches!(cmd, "mod.toggle" | "mod.remove") {
        return evaluate_sandbox_gate(core, cmd, params, target);
    }
    if is_read_only_command(cmd, Some(params)) {
        return Ok(GateDecision::Allow);
    }
    if is_static_l3_command(cmd, Some(params)) {
        return Ok(GateDecision::DelegateCoreL3);
    }
    if cmd == "config.update" && config_only_changes_data_root(core, params).await {
        return Ok(GateDecision::DelegateCoreL3);
    }

    // 下载、安装、补齐、备份、建新版本与无钩子常规配置等不涉及数据安全的操作直接放行（Plan 模式仍拦截）。
    if is_safe_non_destructive_command(cmd, params) {
        return Ok(GateDecision::Allow);
    }

    Ok(classify_mutating_l2(cmd, params))
}

/// 判定不涉及已有数据破坏、任意命令执行、账号或全局配置变更的安全动作（Standard 与 AutoEdit 均自动批准）。
pub(super) fn is_safe_non_destructive_command(cmd: &str, params: &Value) -> bool {
    match cmd {
        "instance.clone"
        | "instance.discard_clone"
        | "mod.install"
        | "mod.bisect"
        | "mc.launch"
        | "mc.stop"
        | "mc.install_instance"
        | "mc.change_loader"
        | "mc.verify_instance"
        | "content.install"
        | "instance.import_url"
        | "system.open_url"
        | "mod.install_missing_deps"
        | "mod.batch_update"
        | "java.install"
        | "saves.backup"
        | "snapshot.create"
        | "snapshot.recover_pending_op"
        | "memory.save" => true,
        "instance.create" => !has_non_empty_hooks(params) && !touches_custom_jvm(params),
        "instance.update" => !touches_hooks_or_custom_jvm(params),
        _ => false,
    }
}

fn classify_mutating_l2(cmd: &str, params: &Value) -> GateDecision {
    let target_summary = summarize_target(cmd, params);
    let (risk_summary, auto_edit_exempt) = match cmd {
        "instance.create" => ("创建带有命令钩子、自定义 Java 或 JVM 参数的版本", false),
        "instance.update" => ("更新版本的钩子脚本、自定义 Java 或 JVM 参数", false),
        "snapshot.rollback" => ("回滚版本配置与模组至指定历史快照", false),
        "snapshot.delete" => ("删除版本的历史配置快照", false),
        "trash.evict" => ("按配额清理本地回收区文件", false),
        "config.update" => ("更新启动器全局配置", false),
        "config.set_mirror_enabled" => ("切换全局下载镜像源启用状态", false),
        "auth.create_offline" => ("创建新的离线游戏账号", false),
        "auth.set_default" => ("切换全局默认游戏账号", false),
        "auth.remove" => ("移除已保存的游戏账号及关联凭据", false),
        "auth.start_microsoft_device"
        | "auth.poll_microsoft_device"
        | "auth.login_microsoft_browser" => ("发起或完成微软正版账号登录", false),
        _ => ("执行启动器写入指令", false),
    };
    GateDecision::ConfirmL2 {
        tool_label: cmd.to_owned(),
        target_summary,
        risk_summary: risk_summary.to_owned(),
        auto_edit_exempt,
    }
}
