//! 将冻结工具参数转换为类型化的核心操作和提交回执。

use std::collections::BTreeMap;
use std::path::Path;

use dmc_core::mc::clones::CloneApplyRequest;
use dmc_core::security::{resolve_in_sandbox, RedactionExit};
use dmc_core::{CallRequest, DmcError, DmcResult, ErrorCode, SandboxAccessMode};
use serde::Serialize;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use super::{
    mutation::{workspace_receipt, Receipt},
    params::Target,
    BatchContext, ToolBatchScheduler,
};

/// 工具成功结果及其可选正式实例提交凭据。
pub(crate) struct Executed {
    /// 可作为结账内容的序列化输出。
    pub(super) value: Value,
    /// 此次已提交的正式实例写入。
    pub(crate) mutation: Option<Receipt>,
}

impl Executed {
    /// 将工具的返回值转换为结构化结账结果。
    pub(super) fn new(value: impl Serialize, mutation: Option<Receipt>) -> DmcResult<Self> {
        Ok(Self {
            value: serde_json::to_value(value)?,
            mutation,
        })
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
    ) -> DmcResult<Executed> {
        let core = &self.core;
        let instance = target.instance.as_deref().unwrap_or_default();
        let clone = target.clone.as_deref();
        let rel = text(args, "rel_path");
        let run = text(args, "run_id");
        let value = match name {
            "goal.update" => args.clone(),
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
                    .edit_workspace(instance, clone, rel, args, &turn.cancel)
                    .await;
            }
            "mod.toggle" | "mod.remove" => {
                return self.change_mod(name, instance, clone, rel, args).await;
            }
            "mod.install" => return self.install_mod(instance, clone, args, &turn.cancel).await,
            "mc.launch" => return self.launch(turn, instance, clone).await,
            "mc.stop" => {
                core.stop_run(run).await?;
                Value::Null
            }
            "log.read" if clone.is_some() => {
                let root = dmc_core::mc::clones::clone_root_for_instance(
                    &core.paths()?.data_root,
                    instance,
                    clone.unwrap_or_default(),
                )?;
                let rel = format!(".dmc/game_logs/{run}.log");
                let path = resolve_in_sandbox(&root, &rel, SandboxAccessMode::CoreInternal)?;
                if path != root.canonicalize()?.join(rel) {
                    return Err(DmcError::sandbox_violation("运行日志不能包含链接别名"));
                }
                let redactor = core.redactor().clone();
                let lines = number(args, "tail_lines", 200);
                let tail = tokio::task::spawn_blocking(move || {
                    use std::io::{BufRead, BufReader, Seek, SeekFrom};
                    let mut file = std::fs::File::open(path)?;
                    let offset = file.metadata()?.len().saturating_sub(512 * 1024);
                    file.seek(SeekFrom::Start(offset))?;
                    let mut reader = BufReader::new(file);
                    if offset != 0 {
                        reader.read_until(b'\n', &mut Vec::new())?;
                    }
                    let mut safe = Vec::new();
                    redactor.redact_stream(reader, &mut safe)?;
                    let content = String::from_utf8_lossy(&safe);
                    let tail: Vec<_> = content
                        .lines()
                        .rev()
                        .take(lines.min(4_096))
                        .map(str::to_owned)
                        .collect();
                    Ok::<_, DmcError>(tail.into_iter().rev().collect::<Vec<_>>())
                })
                .await
                .map_err(|_| DmcError::internal("读取副本日志失败"))??;
                json!({
                    "instance_id": instance,
                    "run_id": run,
                    "lines": tail,
                    "state": core.db()?.get_run(run)?.map(|record| record.state),
                })
            }
            _ => {
                let mut params = args.clone();
                if !instance.is_empty()
                    && !matches!(name, "instance.diff_clone" | "instance.discard_clone")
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
                    )
                {
                    params["clone_id"] = json!(clone);
                }
                if name == "jar.inspect" {
                    params["compact"] = json!(true);
                }
                let token = if super::params::access(name) == super::AccessMode::Mutating {
                    CancellationToken::new()
                } else {
                    turn.cancel.clone()
                };
                let result = self
                    .dispatcher
                    .dispatch_for_session(
                        CallRequest {
                            command: name.to_owned(),
                            params,
                            confirm_token: None,
                        },
                        token,
                        turn.session,
                    )
                    .await?;
                result
            }
        };
        Executed::new(value, None)
    }

    async fn edit_workspace(
        &self,
        instance: &str,
        clone: Option<&str>,
        rel: &str,
        args: &Value,
        cancel: &CancellationToken,
    ) -> DmcResult<Executed> {
        let old = text(args, "old");
        let new = text(args, "new");
        if let Some(clone) = clone {
            let result = self
                .core
                .workspace_edit_clone(instance, clone, rel, old, new)
                .await?;
            return Executed::new(result, None);
        }
        let before_rev = self.core.load_instance(instance)?.mutation_rev;
        if cancel.is_cancelled() {
            return Err(DmcError::cancelled("文件编辑尚未提交"));
        }
        let result = self.core.workspace_edit(instance, rel, old, new).await?;
        let receipt = workspace_receipt(&self.core, instance, before_rev, rel, &result).await;
        Executed::new(result, receipt)
    }

    async fn change_mod(
        &self,
        name: &str,
        instance: &str,
        clone: Option<&str>,
        rel: &str,
        args: &Value,
    ) -> DmcResult<Executed> {
        let file = Path::new(rel)
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| DmcError::invalid_params("无效的模组文件名"))?;
        let enable = args["enabled"].as_bool().unwrap_or_default();
        let toggle = name == "mod.toggle";
        if let Some(id) = clone {
            let result = if toggle {
                self.core
                    .toggle_clone_mod(instance, id, file, enable)
                    .await?
            } else {
                self.core.remove_clone_mod(instance, id, file).await?
            };
            return Executed::new(result, None);
        }
        let result = if toggle {
            self.core
                .toggle_instance_mod(instance, file, enable)
                .await?
        } else {
            self.core.remove_instance_mod(instance, file, false).await?
        };
        let source = result.before_fingerprints.get(rel).cloned().flatten();
        let expected = result
            .changed_paths
            .iter()
            .map(|path| {
                (
                    path.clone(),
                    if path == rel { None } else { source.clone() },
                )
            })
            .collect();
        let unverifiable =
            source.is_none() || result.before_fingerprints.len() != result.changed_paths.len();
        let receipt = Receipt::from_mod(instance, &result, expected).map(|receipt| {
            if unverifiable {
                receipt.interrupted()
            } else {
                receipt
            }
        });
        Executed::new(result, receipt)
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
