//! 将冻结工具参数转换为类型化的核心操作、L2 令牌协同和提交回执。

use std::collections::BTreeMap;

use dmc_core::mc::clones::CloneApplyRequest;
use dmc_core::security::RedactionExit;
use dmc_core::{DmcError, DmcResult, ErrorCode};
use serde::Serialize;
use serde_json::{json, Value};

use super::{
    execute_compact::compact_tool_output_for_ai,
    execute_core::{finalize_formal_core_result, read_clone_log_with_wait},
    mutation::Receipt,
    params::Target,
    policy, BatchContext, ToolBatchScheduler,
};

/// 工具执行结果及其可选正式实例提交凭据。
#[derive(Default)]
pub(crate) struct Executed {
    /// 可作为结账内容的序列化输出。
    pub(super) value: Value,
    /// Full diagnostic evidence for the session-bound artifact store.
    pub(super) detail: Option<Value>,
    /// 此次已提交的正式实例写入。
    pub(crate) mutation: Option<Receipt>,
    /// 推进了正式版本但无连续指纹凭据的写入目标，需显式中断该版本的快捷撤回锚点。
    pub(crate) interrupted_instance: Option<String>,
    /// 工具已执行但返回了业务级错误（如 MCP `isError: true`），需按 `ToolResultStatus::Error` 结账。
    pub(super) is_error: bool,
}

impl Executed {
    /// 将工具的返回值转换为结构化结账结果。
    pub(super) fn new(value: impl Serialize, mutation: Option<Receipt>) -> DmcResult<Self> {
        Ok(Self::from_value(serde_json::to_value(value)?, mutation))
    }

    pub(super) fn from_value(value: Value, mutation: Option<Receipt>) -> Self {
        Self {
            value,
            mutation,
            ..Self::default()
        }
    }
}

impl ToolBatchScheduler {
    /// 对已通过门禁的调用执行类型化操作。
    pub(super) async fn execute(
        &self,
        turn: &BatchContext<'_>,
        name: &str,
        args: &Value,
        target: Target,
        apply_request: Option<CloneApplyRequest>,
        approved_l2: bool,
    ) -> DmcResult<Executed> {
        let core = &self.core;
        if let Some(binding) = self.tools.mcp_binding(name) {
            return self.dispatch_mcp(turn, binding, args).await;
        }
        let instance = target.instance.as_deref().unwrap_or_default();
        let clone = target.clone.as_deref();
        let rel = text(args, "rel_path").replace('\\', "/");
        let run = text(args, "run_id");
        let value = match name {
            "artifact.read" => super::artifact_page::read(core, turn.session, args).await?,
            "goal.update" => args.clone(),
            "web.search" => super::web_tools::execute_web_search(core, args, &turn.cancel).await?,
            "web.fetch" => super::web_tools::execute_web_fetch(core, args, &turn.cancel).await?,
            "memory.save" => return self.save_memory(args).await,
            "launcher.schema" => policy::launcher_schema_payload(&self.tools, args)?,
            "launcher.invoke" => {
                let inner_cmd = text(args, "command");
                let mut inner_params = args
                    .get("params")
                    .filter(|v| v.is_object())
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                let is_modpack = inner_cmd == "content.install"
                    && inner_params
                        .get("content_kind")
                        .or_else(|| inner_params.get("project_type"))
                        .and_then(Value::as_str)
                        .is_some_and(|k| k.trim().eq_ignore_ascii_case("modpack"));
                let has_instance_id = inner_params
                    .get("instance_id")
                    .or_else(|| inner_params.get("id"))
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.trim().is_empty());
                if clone.is_some()
                    && !instance.is_empty()
                    && !is_modpack
                    && !has_instance_id
                    && matches!(
                        inner_cmd,
                        "content.install"
                            | "jar.inspect"
                            | "mod.list"
                            | "workspace.list"
                            | "workspace.read"
                            | "workspace.write"
                            | "workspace.delete"
                            | "workspace.search"
                    )
                {
                    inner_params["instance_id"] = json!(instance);
                }
                if inner_cmd == "saves.list" && turn.mode == crate::runtime::HarnessMode::Plan {
                    let list = core.list_instance_saves_readonly(instance).await?;
                    return Executed::new(list, None);
                }
                let value = self
                    .dispatch_core_with_confirm(turn, inner_cmd, inner_params, approved_l2)
                    .await?;
                let value = compact_tool_output_for_ai(inner_cmd, value);
                return Ok(finalize_formal_core_result(
                    inner_cmd, instance, clone, value,
                ));
            }
            "instance.clone" => {
                let meta = core.create_instance_clone(instance).await?;
                json!({"clone_id": meta.clone_id, "source_instance_id": meta.source_instance_id,
                    "base_mutation_rev": meta.base_mutation_rev})
            }
            "instance.apply_clone" => {
                let request =
                    apply_request.ok_or_else(|| DmcError::internal("缺少已确认的副本差异"))?;
                if request.expected_source_instance_id.as_deref() != Some(instance)
                    || request.expected_all_diff_paths.is_none()
                {
                    return Err(DmcError::conflict("副本来源或差异范围与已确认的卡片不符。"));
                }
                let mut before: BTreeMap<_, _> = request
                    .expected_entries
                    .iter()
                    .flatten()
                    .map(|(path, entry)| (path.clone(), entry.formal_sha256.clone()))
                    .collect();
                let change = core.apply_instance_clone(request).await.map_err(|error| {
                    if error.code == ErrorCode::Conflict {
                        DmcError::conflict(
                            "副本差异或试跑验证状态已变更，请重新确认更新后的差异卡。",
                        )
                    } else {
                        error
                    }
                })?;
                before.retain(|path, _| change.target_fingerprints.contains_key(path));
                let receipt = Receipt::from_apply(instance, &change).with_before(before);
                return Executed::new(&change, Some(receipt));
            }
            "workspace.edit" => {
                return self
                    .edit_workspace(instance, clone, &rel, args, &turn.cancel)
                    .await;
            }
            "mod.toggle" | "mod.remove" => {
                return self.change_mod(name, instance, clone, &rel, args).await;
            }
            "mod.install" => return self.install_mod(instance, clone, args, &turn.cancel).await,
            "mc.preflight" => return self.preflight(turn, args).await,
            "mod.bisect" => return self.bisect(turn, args).await,
            "mc.launch" => return self.launch(turn, instance, clone).await,
            "mc.stop" => {
                core.stop_run(run).await?;
                Value::Null
            }
            "log.read" if clone.is_some() => {
                let clone_id = clone.unwrap_or_default();
                let lines = number(args, "tail_lines", 200);
                let wait_secs = number(args, "wait_secs", 0) as u64;
                read_clone_log_with_wait(
                    core,
                    instance,
                    clone_id,
                    run,
                    lines,
                    wait_secs,
                    &turn.cancel,
                )
                .await?
            }
            _ => {
                let mut params = args.clone();
                let is_modpack = name == "content.install"
                    && text(args, "content_kind").eq_ignore_ascii_case("modpack");
                if !instance.is_empty()
                    && !is_modpack
                    && !matches!(
                        name,
                        "instance.diff_clone" | "instance.discard_clone" | "instance.create"
                    )
                {
                    params["instance_id"] = json!(instance);
                }
                if clone.is_some()
                    && matches!(
                        name,
                        "crash.analyze"
                            | "jar.inspect"
                            | "mod.list"
                            | "workspace.read"
                            | "workspace.search"
                            | "content.install"
                    )
                {
                    params["clone_id"] = json!(clone);
                }
                if name == "jar.inspect" {
                    params["compact"] = json!(true);
                }
                let value = self
                    .dispatch_core_with_confirm(turn, name, params, approved_l2)
                    .await?;
                let value = compact_tool_output_for_ai(name, value);
                return Ok(finalize_formal_core_result(name, instance, clone, value));
            }
        };
        Ok(Executed::from_value(value, None))
    }

    async fn save_memory(&self, args: &Value) -> DmcResult<Executed> {
        use crate::memory_store::{
            merge_memory_content, read_instance_notes, require_editable, update_global_memory,
            write_instance_notes, GLOBAL_MEMORY_MAX_BYTES, INSTANCE_NOTES_MAX_BYTES,
            INSTANCE_NOTES_REL,
        };

        let scope = text(args, "scope").trim().to_ascii_lowercase();
        let mode = text(args, "mode").trim().to_ascii_lowercase();
        let content = text(args, "content");
        let (target, bytes, mutation) = match scope.as_str() {
            "global" => {
                let core = std::sync::Arc::clone(&self.core);
                let update_mode = mode.clone();
                let content = content.to_owned();
                let saved = crate::blocking::run(move || {
                    update_global_memory(&core, |note| {
                        require_editable(note)?;
                        merge_memory_content(
                            &note.content,
                            &update_mode,
                            &content,
                            GLOBAL_MEMORY_MAX_BYTES,
                            core.redactor(),
                        )
                    })
                })
                .await?;
                ("global:ai_memory.md".to_owned(), saved.bytes, None)
            }
            "instance" => {
                let id = text(args, "instance_id").trim();
                if id.is_empty() {
                    return Err(DmcError::invalid_params(
                        "memory.save(scope=instance) 必须指定 instance_id。",
                    ));
                }
                let note = read_instance_notes(&self.core, id).await?;
                require_editable(&note)?;
                let merged = merge_memory_content(
                    &note.content,
                    &mode,
                    content,
                    INSTANCE_NOTES_MAX_BYTES,
                    self.core.redactor(),
                )?;
                let (committed, saved) = write_instance_notes(
                    &self.core,
                    id,
                    &merged,
                    note.sha256.as_deref(),
                    "memory.save",
                )
                .await?;
                let receipt = committed.snapshot_id.map(|snapshot| {
                    let before = BTreeMap::from([(INSTANCE_NOTES_REL.to_owned(), note.sha256)]);
                    let after = committed
                        .changed_files
                        .into_iter()
                        .map(|path| (path, saved.sha256.clone()))
                        .collect();
                    Receipt::new(
                        id,
                        snapshot,
                        committed.before_rev,
                        committed.after_rev,
                        after,
                    )
                    .with_before(before)
                });
                (
                    format!("instance:{id}/{INSTANCE_NOTES_REL}"),
                    saved.bytes,
                    receipt,
                )
            }
            _ => {
                return Err(DmcError::invalid_params(
                    "scope 必须为 global 或 instance。",
                ))
            }
        };
        Executed::new(
            json!({
                "saved": true, "target": target, "mode": mode, "bytes": bytes,
                "note": "已保存并脱敏，将在后续新建会话时自动注入上下文。",
            }),
            mutation,
        )
    }
}

/// 读取可选的字符串参数。
pub(super) fn text<'a>(args: &'a Value, key: &str) -> &'a str {
    args[key].as_str().unwrap_or_default()
}

/// 读取可选的无符号数值参数。
pub(super) fn number(args: &Value, key: &str, default: usize) -> usize {
    args[key]
        .as_u64()
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(default)
}

/// 对风险摘要执行工具出口脱敏。
pub(super) fn safe_target(core: &dmc_core::AppCore, target: &str) -> String {
    core.redactor()
        .redact_for_exit(RedactionExit::ToolResult, target)
}
