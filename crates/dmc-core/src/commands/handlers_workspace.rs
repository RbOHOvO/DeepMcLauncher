//! 对实例工作区文件操作统一评估路径风险并执行授权。

use std::path::Path;

use serde_json::Value;

use crate::mc::InstanceSubdirKind;
use crate::security::{evaluate_risk, RiskTarget};
use crate::{DmcError, DmcResult, RiskLevel};

use super::schema::result;
use super::schema_extra::{
    WorkspaceEdit, WorkspacePath, WorkspaceRead, WorkspaceSearch, WorkspaceWrite,
};
use super::Invocation;

/// 列出允许的工作区目录。
pub(super) async fn workspace_list(ctx: Invocation<'_>, p: WorkspacePath) -> DmcResult<Value> {
    authorize_workspace(&ctx, &p.instance_id, &p.rel_path).await?;
    result(
        ctx.core()
            .workspace_list(&p.instance_id, &p.rel_path)
            .await?,
    )
}

/// 分页读取工作区文本。
pub(super) async fn workspace_read(ctx: Invocation<'_>, p: WorkspaceRead) -> DmcResult<Value> {
    authorize_workspace(&ctx, &p.instance_id, &p.rel_path).await?;
    result(
        ctx.core()
            .workspace_read(
                &p.instance_id,
                &p.rel_path,
                p.offset_line,
                p.limit_lines,
                p.max_bytes,
            )
            .await?,
    )
}

/// 提交工作区文本写入。
pub(super) async fn workspace_write(ctx: Invocation<'_>, p: WorkspaceWrite) -> DmcResult<Value> {
    authorize_workspace(&ctx, &p.instance_id, &p.rel_path).await?;
    result(
        ctx.core()
            .workspace_write_checked(
                &p.instance_id,
                &p.rel_path,
                &p.text,
                p.expected_sha256.as_deref(),
                p.expected_absent,
            )
            .await?,
    )
}

/// 替换工作区内的唯一匹配。
pub(super) async fn workspace_edit(ctx: Invocation<'_>, p: WorkspaceEdit) -> DmcResult<Value> {
    authorize_workspace(&ctx, &p.instance_id, &p.rel_path).await?;
    result(
        ctx.core()
            .workspace_edit(&p.instance_id, &p.rel_path, &p.old, &p.new)
            .await?,
    )
}

/// 删除指定玩家文件。
pub(super) async fn workspace_delete(ctx: Invocation<'_>, p: WorkspacePath) -> DmcResult<Value> {
    authorize_workspace(&ctx, &p.instance_id, &p.rel_path).await?;
    ctx.core()
        .workspace_delete(&p.instance_id, &p.rel_path)
        .await?;
    Ok(Value::Null)
}

/// 在工作区内搜索文本。
pub(super) async fn workspace_search(ctx: Invocation<'_>, p: WorkspaceSearch) -> DmcResult<Value> {
    authorize_workspace(&ctx, &p.instance_id, &p.rel_path).await?;
    result(
        ctx.core()
            .workspace_search(
                &p.instance_id,
                &p.rel_path,
                &p.query,
                p.case_insensitive,
                p.max_files,
                p.max_hits,
            )
            .await?,
    )
}

async fn authorize_workspace(ctx: &Invocation<'_>, id: &str, relative: &str) -> DmcResult<()> {
    let (core, id, rel, cmd) = (
        ctx.core().clone(),
        id.to_owned(),
        relative.to_owned(),
        ctx.request.command.clone(),
    );
    let risk = tokio::task::spawn_blocking(move || -> DmcResult<RiskLevel> {
        let root = core.resolve_instance_subdir(&id, InstanceSubdirKind::Root)?;
        evaluate_risk(
            &cmd,
            RiskTarget::Instance {
                root: &root,
                relative: Some(Path::new(&rel)),
                is_clone: false,
            },
        )
    })
    .await
    .map_err(|err| DmcError::internal(format!("工作区风险评估任务异常：{err}")))??;
    ctx.authorize(risk, relative, "更改版本工作区。").await
}
