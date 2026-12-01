//! 读取脱敏运行日志，调用离线崩溃诊断并授权导出崩溃包。

use std::path::PathBuf;

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{DmcError, DmcResult, RiskLevel};

use super::schema::result;
use super::Invocation;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
/// 日志读取目标与尾部行数。
pub(super) struct LogRead {
    instance_id: String,
    run_id: String,
    #[serde(default = "default_tail")]
    tail_lines: usize,
    #[serde(default)]
    wait_secs: u64,
}

fn default_tail() -> usize {
    200
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
/// 离线崩报输入。
pub(super) struct CrashAnalyze {
    #[serde(alias = "id")]
    instance_id: String,
    run_id: Option<String>,
    exit_code: Option<i32>,
    extra_log_tail: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
/// 崩报与宿主机导出目标。
pub(super) struct CrashExport {
    instance_id: String,
    run_id: Option<String>,
    exit_code: Option<i32>,
    #[serde(alias = "zip_path")]
    output_zip_path: PathBuf,
}

/// 返回已脱敏运行日志和状态；可选等待至多 15 秒，进程提前退出时立即返回。
pub(super) async fn read_log(ctx: Invocation<'_>, p: LogRead) -> DmcResult<Value> {
    let db = ctx.core().db()?.clone();
    let wait_secs = p.wait_secs.min(15);
    let mut run_info = lookup_formal_run(&db, &p.run_id, &p.instance_id).await?;
    if wait_secs > 0 {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(wait_secs);
        while matches!(
            run_info.map(|(state, _)| state),
            Some(crate::RunState::Starting | crate::RunState::Running)
        ) {
            let now = tokio::time::Instant::now();
            if now >= deadline {
                break;
            }
            let tick = (deadline - now).min(std::time::Duration::from_millis(400));
            tokio::select! {
                biased;
                () = ctx.cancel.cancelled() => {
                    return Err(DmcError::cancelled("读取运行日志已取消。"));
                }
                () = tokio::time::sleep(tick) => {}
            }
            run_info = lookup_formal_run(&db, &p.run_id, &p.instance_id).await?;
        }
    }
    let lines = ctx
        .core()
        .read_run_log(&p.instance_id, &p.run_id, p.tail_lines)
        .await?;
    let (state, exit_code) = match run_info {
        Some((s, code)) => (Some(s), code),
        None => (None, None),
    };
    Ok(json!({
        "instance_id": p.instance_id,
        "run_id": p.run_id,
        "lines": lines,
        "state": state,
        "exit_code": exit_code,
    }))
}

async fn lookup_formal_run(
    db: &std::sync::Arc<crate::storage::AppDb>,
    run_id: &str,
    inst_id: &str,
) -> DmcResult<Option<(crate::RunState, Option<i32>)>> {
    let (db, run_id, inst_id) = (db.clone(), run_id.to_owned(), inst_id.to_owned());
    tokio::task::spawn_blocking(move || -> DmcResult<_> {
        Ok(db
            .get_run(&run_id)?
            .filter(|run| run.instance_id == inst_id && run.clone_id.is_none())
            .map(|run| (run.state, run.exit_code)))
    })
    .await
    .map_err(|err| DmcError::internal(format!("读取运行状态任务异常：{err}")))?
}

/// 运行现有的离线诊断规则。
pub(super) async fn analyze_crash(ctx: Invocation<'_>, p: CrashAnalyze) -> DmcResult<Value> {
    result(
        ctx.core()
            .analyze_instance_crash(&p.instance_id, p.exit_code, p.run_id, p.extra_log_tail)
            .await?,
    )
}

/// 审批后把脱敏崩溃包写到指定路径。
pub(super) async fn export_crash(ctx: Invocation<'_>, p: CrashExport) -> DmcResult<Value> {
    let path = &p.output_zip_path;
    let is_zip = path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"));
    if !path.is_absolute() || !is_zip {
        return Err(DmcError::invalid_params("需要绝对 ZIP 路径。"));
    }
    let file = path
        .file_name()
        .ok_or_else(|| DmcError::invalid_params("缺少 ZIP 文件名。"))?;
    crate::storage::validate_id(&p.instance_id)?;
    ctx.dispatcher.require_approval_channel()?;
    let output = {
        let parent = path
            .parent()
            .ok_or_else(|| DmcError::invalid_params("缺少 ZIP 父目录。"))?;
        tokio::fs::canonicalize(parent).await?.join(file)
    };
    ctx.authorize(
        RiskLevel::Critical,
        &output.display().to_string(),
        "导出脱敏崩溃包，可能覆盖指定 ZIP。",
    )
    .await?;
    let bundle = crate::content::crash::export_with_launcher_log(
        ctx.core(),
        &p.instance_id,
        p.run_id,
        p.exit_code,
        output,
        Some(ctx.core().paths()?.app_dir.join("logs")),
    )
    .await?;
    Ok(json!({"output_zip_path": bundle.output_zip_path, "file_count": bundle.file_count}))
}
