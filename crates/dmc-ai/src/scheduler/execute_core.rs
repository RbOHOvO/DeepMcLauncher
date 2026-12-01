//! 核心命令派发、L2 一次性确认令牌协同及正式版本写入撤回回执收口。

use std::sync::Arc;
use std::time::Duration;

use dmc_core::content::mods::ModMutationResult;
use dmc_core::security::resolve_in_sandbox;
use dmc_core::{AppCore, CallRequest, DmcError, DmcResult, ErrorCode, RunState, SandboxAccessMode};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use super::{
    execute::Executed, feedback, mutation::Receipt, policy, BatchContext, ToolBatchScheduler,
};
use crate::cards::{AiCard, ApprovalCard};

impl ToolBatchScheduler {
    /// 向核心 `CommandDispatcher` 派发命令，并在遇 `ConfirmationRequired` 时与 L2 审批卡协同消费一次性令牌。
    pub(super) async fn dispatch_core_with_confirm(
        &self,
        turn: &BatchContext<'_>,
        command: &str,
        params: Value,
        approved_l2: bool,
    ) -> DmcResult<Value> {
        let cancel = if command == "instance.discard_clone" {
            CancellationToken::new()
        } else {
            turn.cancel.clone()
        };
        let first = self
            .dispatcher
            .dispatch_for_session(
                CallRequest {
                    command: command.to_owned(),
                    params: params.clone(),
                    confirm_token: None,
                },
                cancel.clone(),
                turn.session,
            )
            .await;
        let Err(err) = first else {
            return first;
        };
        if err.code != ErrorCode::ConfirmationRequired {
            return Err(err);
        }
        let Some(token) = extract_confirm_token(err.hint.as_deref()) else {
            return Err(err);
        };
        if !approved_l2 {
            let reply = self
                .ask(
                    turn,
                    AiCard::Approval(ApprovalCard {
                        tool_name: command.to_owned(),
                        target_summary: policy::summarize_target(command, &params),
                        risk_summary: err.message.clone(),
                    }),
                )
                .await?;
            feedback::require_approval(reply.decision)?;
        }
        if turn.cancel.is_cancelled() {
            return Err(DmcError::cancelled("工具尚未开始执行"));
        }
        self.dispatcher
            .dispatch_for_session(
                CallRequest {
                    command: command.to_owned(),
                    params,
                    confirm_token: Some(token),
                },
                cancel,
                turn.session,
            )
            .await
    }
}

/// 将正式版本核心写命令的返回值绑定到撤回凭据或显式中断锚点，保证 `TurnUndoTracker` 状态一致。
pub(super) fn finalize_formal_core_result(
    cmd: &str,
    instance: &str,
    clone: Option<&str>,
    value: Value,
) -> Executed {
    if clone.is_some() || instance.is_empty() {
        return Executed::from_value(value, None);
    }
    let interrupted = if matches!(
        cmd,
        "content.install" | "mod.batch_update" | "mod.install_missing_deps"
    ) {
        if let Ok(mut change) = ModMutationResult::deserialize(&value) {
            if change.pre_snapshot_id.is_none() && change.changed_paths.is_empty() {
                return Executed::from_value(value, None);
            }
            let expected = std::mem::take(&mut change.after_fingerprints);
            if let Some(receipt) = Receipt::from_mod(instance, &change, expected) {
                return Executed::from_value(value, Some(receipt));
            }
        }
        !(cmd == "content.install"
            && value
                .get("requires_manual_download")
                .and_then(Value::as_bool)
                == Some(true))
    } else {
        matches!(
            cmd,
            "instance.update"
                | "instance.delete"
                | "content.import_local"
                | "mc.change_loader"
                | "workspace.write"
                | "workspace.delete"
                | "snapshot.rollback"
                | "snapshot.recover_pending_op"
                | "saves.restore"
                | "saves.delete"
        )
    };
    Executed {
        value,
        interrupted_instance: interrupted.then(|| instance.to_owned()),
        ..Default::default()
    }
}

fn extract_confirm_token(hint: Option<&str>) -> Option<String> {
    let rest = hint?.split_once("confirm_token=")?.1;
    let token: String = rest.chars().take_while(|c| c.is_ascii_hexdigit()).collect();
    (token.len() == 32).then_some(token)
}

/// 读取隔离副本的脱敏运行日志，可选等待至多 15 秒并在进程提前退出时立即返回。
pub(super) async fn read_clone_log_with_wait(
    core: &Arc<AppCore>,
    instance: &str,
    clone: &str,
    run: &str,
    tail_lines: usize,
    wait_secs: u64,
    cancel: &CancellationToken,
) -> DmcResult<Value> {
    let wait_secs = wait_secs.min(15);
    let mut run_info = lookup_run_state(core, run).await?;
    if wait_secs > 0 {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(wait_secs);
        while matches!(
            run_info.map(|(state, _)| state),
            Some(RunState::Starting | RunState::Running)
        ) {
            let now = tokio::time::Instant::now();
            if now >= deadline {
                break;
            }
            let tick = (deadline - now).min(Duration::from_millis(400));
            tokio::select! {
                biased;
                () = cancel.cancelled() => {
                    return Err(DmcError::cancelled("读取副本运行日志已取消。"));
                }
                () = tokio::time::sleep(tick) => {}
            }
            run_info = lookup_run_state(core, run).await?;
        }
    }
    let core_cloned = Arc::clone(core);
    let (instance_id, clone_id, run_id) = (instance.to_owned(), clone.to_owned(), run.to_owned());
    let tail = crate::blocking::run(move || {
        use std::io::{BufRead, BufReader, Seek, SeekFrom};
        let root = dmc_core::mc::clones::clone_root_for_instance(
            &core_cloned.paths()?.data_root,
            &instance_id,
            &clone_id,
        )?;
        let rel = format!(".dmc/game_logs/{run_id}.log");
        let path = resolve_in_sandbox(&root, &rel, SandboxAccessMode::CoreInternal)?;
        if path != root.canonicalize()?.join(rel) {
            return Err(DmcError::sandbox_violation("运行日志不能包含链接别名"));
        }
        let mut file = std::fs::File::open(path)?;
        let offset = file.metadata()?.len().saturating_sub(512 * 1024);
        file.seek(SeekFrom::Start(offset))?;
        let mut reader = BufReader::new(file);
        if offset != 0 {
            reader.read_until(b'\n', &mut Vec::new())?;
        }
        let mut safe = Vec::new();
        core_cloned.redactor().redact_stream(reader, &mut safe)?;
        let content = String::from_utf8_lossy(&safe);
        let tail: Vec<_> = content
            .lines()
            .rev()
            .take(tail_lines.min(4_096))
            .map(str::to_owned)
            .collect();
        Ok(tail.into_iter().rev().collect::<Vec<_>>())
    })
    .await?;
    let (state, exit_code) = match run_info {
        Some((s, code)) => (Some(s), code),
        None => (None, None),
    };
    Ok(json!({
        "instance_id": instance,
        "run_id": run,
        "lines": tail,
        "state": state,
        "exit_code": exit_code,
    }))
}

async fn lookup_run_state(
    core: &Arc<AppCore>,
    run_id: &str,
) -> DmcResult<Option<(RunState, Option<i32>)>> {
    let core = Arc::clone(core);
    let run_id = run_id.to_owned();
    crate::blocking::run(move || {
        Ok(core
            .db()?
            .get_run(&run_id)?
            .map(|record| (record.state, record.exit_code)))
    })
    .await
}
