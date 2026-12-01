//! 副本生命周期、定向操作与会话产物的命令入口。

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;

use crate::mc::clones::CloneApplyRequest;
use crate::{DmcError, DmcResult};

use super::schema::{result, InstanceId};
use super::Invocation;

/// 副本生命周期命令的目标。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct CloneId {
    clone_id: String,
}

/// 由运行时绑定会话的产物读取请求。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ReadArtifact {
    artifact_id: String,
    #[serde(default)]
    offset_line: usize,
    #[serde(default = "default_lines")]
    limit_lines: usize,
    #[serde(default)]
    query: Option<String>,
}

fn default_lines() -> usize {
    200
}

fn default_files() -> usize {
    1000
}

/// 从已存在的正式实例创建测试副本。
pub(super) async fn create_clone(ctx: Invocation<'_>, p: InstanceId) -> DmcResult<Value> {
    result(
        ctx.core()
            .create_instance_clone_cancellable(&p.instance_id, ctx.cancel.clone())
            .await?,
    )
}

/// Reconcile durable process identity before returning the active snapshot.
pub(super) async fn list_active_runs(
    ctx: Invocation<'_>,
    _: super::schema::Empty,
) -> DmcResult<Value> {
    let db = ctx.core().db()?.clone();
    tokio::task::spawn_blocking(move || {
        db.reconcile_active_runs()?;
        result(db.list_non_exited_runs()?)
    })
    .await
    .map_err(|err| DmcError::internal(format!("Active run snapshot failed: {err}")))?
}

/// Return tracked progress alongside installs that may still be resolving metadata.
pub(super) async fn list_active_tasks(
    ctx: Invocation<'_>,
    _: super::schema::Empty,
) -> DmcResult<Value> {
    Ok(serde_json::json!({
        "tasks": ctx.core().events().active_tasks(),
        "installing_instances": ctx.core().installing_instances(),
    }))
}

/// 返回副本与正式实例的三方差异。
pub(super) async fn diff_clone(ctx: Invocation<'_>, p: CloneId) -> DmcResult<Value> {
    result(ctx.core().diff_instance_clone(&p.clone_id).await?)
}

/// 应用所选副本变更。
pub(super) async fn apply_clone(ctx: Invocation<'_>, p: CloneApplyRequest) -> DmcResult<Value> {
    result(ctx.core().apply_instance_clone(p).await?)
}

/// 销毁闲置的隔离副本。
pub(super) async fn discard_clone(ctx: Invocation<'_>, p: CloneId) -> DmcResult<Value> {
    ctx.core().discard_instance_clone(&p.clone_id).await?;
    Ok(Value::Null)
}

/// 使用可信调用方绑定的会话读取产物（支持可选不区分大小写关键词过滤）。
pub(super) async fn read_artifact(ctx: Invocation<'_>, p: ReadArtifact) -> DmcResult<Value> {
    let session = ctx
        .session_id
        .ok_or_else(|| DmcError::sandbox_violation("读取产物需要由调用方绑定可信会话。"))?
        .to_owned();
    let store = ctx.core().artifact_store()?;
    let (artifact_id, offset_line, limit_lines, query) =
        (p.artifact_id, p.offset_line, p.limit_lines, p.query);
    let page = tokio::task::spawn_blocking(move || {
        store.read_artifact_page_filtered(
            &session,
            &artifact_id,
            offset_line,
            limit_lines,
            query.as_deref(),
        )
    })
    .await
    .map_err(|err| DmcError::internal(format!("读取产物任务异常：{err}")))??;
    result(page)
}

// 统一目标字段，同时保留各命令对未知字段的拒绝。
macro_rules! clone_params {
    ($(#[$doc:meta] struct $name:ident { $($field:tt)* })*) => {$(
        #[$doc]
        #[derive(Deserialize, JsonSchema)]
        #[serde(deny_unknown_fields)]
        pub(super) struct $name {
            #[serde(alias = "id")]
            instance_id: String,
            #[serde(default)]
            clone_id: Option<String>,
            $($field)*
        }

        impl $name {
            fn clone_id(&self) -> DmcResult<&str> {
                self.clone_id.as_deref().ok_or_else(|| DmcError::invalid_params("缺少副本标识。"))
            }
        }
    )*};
}

clone_params! {
    /// 指定源实例及其可选副本。
    struct Target {}

    /// 模组体检输入及展示格式。
    struct CloneInspect {
        #[serde(default)]
        compact: bool,
    }

    /// 副本模组的启停请求。
    struct CloneToggle {
        file_name: String,
        #[serde(alias = "enabled")]
        enable: bool,
    }

    /// 副本模组删除请求。
    struct CloneRemove {
        file_name: String,
        #[serde(default, rename = "has_remote_source")]
        _has_remote_source: bool,
    }

    /// 副本崩溃诊断输入。
    struct CloneCrash {
        run_id: Option<String>,
        exit_code: Option<i32>,
        extra_log_tail: Option<String>,
    }

    /// 指定副本工作区的文件或目录。
    struct CloneWorkspace {
        #[serde(alias = "path")]
        rel_path: String,
    }

    /// 副本工作区的分页读取窗口。
    struct CloneWorkspaceRead {
        #[serde(alias = "path")]
        rel_path: String,
        #[serde(default)]
        offset_line: usize,
        #[serde(default = "default_lines")]
        limit_lines: usize,
        max_bytes: Option<u64>,
    }

    /// 副本工作区的全文写入请求。
    struct CloneWorkspaceWrite {
        #[serde(alias = "path")]
        rel_path: String,
        text: String,
    }

    /// 副本工作区的字面文本替换请求。
    struct CloneWorkspaceEdit {
        #[serde(alias = "path")]
        rel_path: String,
        old: String,
        new: String,
    }

    /// 副本工作区的文本搜索请求。
    struct CloneWorkspaceSearch {
        #[serde(alias = "path")]
        rel_path: String,
        query: String,
        #[serde(default)]
        case_insensitive: bool,
        #[serde(default = "default_files")]
        max_files: usize,
        #[serde(default = "default_lines")]
        max_hits: usize,
    }
}

/// 定向执行副本模组体检。
pub(super) async fn inspect_clone(ctx: Invocation<'_>, p: CloneInspect) -> DmcResult<Value> {
    let report = ctx
        .core()
        .inspect_target_mods(&p.instance_id, Some(p.clone_id()?))
        .await?;
    if p.compact {
        result(report.to_redacted_ai_compact_view(ctx.core().redactor()))
    } else {
        result(report)
    }
}

/// 列出副本模组及其状态。
pub(super) async fn list_clone_mods(ctx: Invocation<'_>, p: Target) -> DmcResult<Value> {
    result(
        ctx.core()
            .list_clone_mods(&p.instance_id, p.clone_id()?)
            .await?,
    )
}

/// 切换副本模组的启用状态。
pub(super) async fn toggle_clone_mod(ctx: Invocation<'_>, p: CloneToggle) -> DmcResult<Value> {
    result(
        ctx.core()
            .toggle_clone_mod(&p.instance_id, p.clone_id()?, &p.file_name, p.enable)
            .await?,
    )
}

/// 删除副本中的模组。
pub(super) async fn remove_clone_mod(ctx: Invocation<'_>, p: CloneRemove) -> DmcResult<Value> {
    result(
        ctx.core()
            .remove_clone_mod(&p.instance_id, p.clone_id()?, &p.file_name)
            .await?,
    )
}

/// 定向分析副本内的崩溃。
pub(super) async fn analyze_clone_crash(ctx: Invocation<'_>, p: CloneCrash) -> DmcResult<Value> {
    let clone_id = p.clone_id()?.to_owned();
    result(
        ctx.core()
            .analyze_clone_crash(
                &p.instance_id,
                &clone_id,
                p.exit_code,
                p.run_id,
                p.extra_log_tail,
            )
            .await?,
    )
}

/// 列出副本工作区。
pub(super) async fn clone_list(ctx: Invocation<'_>, p: CloneWorkspace) -> DmcResult<Value> {
    result(
        ctx.core()
            .workspace_list_clone(&p.instance_id, p.clone_id()?, &p.rel_path)
            .await?,
    )
}

/// 读取副本工作区文本。
pub(super) async fn clone_read(ctx: Invocation<'_>, p: CloneWorkspaceRead) -> DmcResult<Value> {
    result(
        ctx.core()
            .workspace_read_clone(
                &p.instance_id,
                p.clone_id()?,
                &p.rel_path,
                p.offset_line,
                p.limit_lines,
                p.max_bytes,
            )
            .await?,
    )
}

/// 写入副本工作区文本。
pub(super) async fn clone_write(ctx: Invocation<'_>, p: CloneWorkspaceWrite) -> DmcResult<Value> {
    result(
        ctx.core()
            .workspace_write_clone(&p.instance_id, p.clone_id()?, &p.rel_path, &p.text)
            .await?,
    )
}

/// 修改副本工作区文本。
pub(super) async fn clone_edit(ctx: Invocation<'_>, p: CloneWorkspaceEdit) -> DmcResult<Value> {
    result(
        ctx.core()
            .workspace_edit_clone(&p.instance_id, p.clone_id()?, &p.rel_path, &p.old, &p.new)
            .await?,
    )
}

/// 删除副本工作区文件。
pub(super) async fn clone_delete(ctx: Invocation<'_>, p: CloneWorkspace) -> DmcResult<Value> {
    ctx.core()
        .workspace_delete_clone(&p.instance_id, p.clone_id()?, &p.rel_path)
        .await?;
    Ok(Value::Null)
}

/// 搜索副本工作区内的文本。
pub(super) async fn clone_search(ctx: Invocation<'_>, p: CloneWorkspaceSearch) -> DmcResult<Value> {
    result(
        ctx.core()
            .workspace_search_clone(
                &p.instance_id,
                p.clone_id()?,
                &p.rel_path,
                &p.query,
                p.case_insensitive,
                p.max_files,
                p.max_hits,
            )
            .await?,
    )
}
