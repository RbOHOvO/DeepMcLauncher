//! 把市场、体检、模组、日志、崩报与工作区指令转发给 Wave 2 应用入口。

use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::content::mods::{BatchUpdatePlan, MissingDepResolutionPlan};
use crate::content::search::ContentSearchRequest;
use crate::mc::InstanceSubdirKind;
use crate::security::{evaluate_risk, RiskTarget};
use crate::{DmcError, DmcResult, RiskLevel};

use super::schema::InstanceId;
use super::{schema::result, Invocation};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
/// 模组体检目标与输出选项。
pub(super) struct Inspect {
    instance_id: String,
    #[serde(default)]
    compact: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
/// 中文词典查询与条数上限。
pub(super) struct SearchZh {
    query: String,
    #[serde(default = "search_limit")]
    limit: usize,
}

fn search_limit() -> usize {
    10
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
/// 单个模组与所需启用状态。
pub(super) struct ToggleMod {
    instance_id: String,
    file_name: String,
    #[serde(alias = "enabled")]
    enable: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
/// 待移除模组及远端来源标记。
pub(super) struct RemoveMod {
    instance_id: String,
    file_name: String,
    #[serde(default)]
    has_remote_source: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
/// 已选缺失前置方案。
pub(super) struct InstallDeps {
    instance_id: String,
    plan: MissingDepResolutionPlan,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
/// 已选模组更新方案。
pub(super) struct BatchUpdate {
    instance_id: String,
    plan: BatchUpdatePlan,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
/// 日志读取目标与尾部行数。
pub(super) struct LogRead {
    instance_id: String,
    run_id: String,
    #[serde(default = "default_tail")]
    tail_lines: usize,
}

fn default_tail() -> usize {
    200
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
/// 离线崩报输入。
pub(super) struct CrashAnalyze {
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

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
/// 实例内工作区相对路径。
pub(super) struct WorkspacePath {
    instance_id: String,
    #[serde(alias = "path")]
    rel_path: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
/// 工作区文本读取窗口。
pub(super) struct WorkspaceRead {
    instance_id: String,
    #[serde(alias = "path")]
    rel_path: String,
    #[serde(default)]
    offset_line: usize,
    #[serde(default = "default_tail")]
    limit_lines: usize,
    max_bytes: Option<u64>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
/// 工作区文本替换内容。
pub(super) struct WorkspaceWrite {
    instance_id: String,
    #[serde(alias = "path")]
    rel_path: String,
    text: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
/// 工作区唯一文本替换。
pub(super) struct WorkspaceEdit {
    instance_id: String,
    #[serde(alias = "path")]
    rel_path: String,
    old: String,
    new: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
/// 工作区搜索与资源边界。
pub(super) struct WorkspaceSearch {
    instance_id: String,
    #[serde(alias = "path")]
    rel_path: String,
    query: String,
    #[serde(default)]
    case_insensitive: bool,
    #[serde(default = "default_max_files")]
    max_files: usize,
    #[serde(default = "default_tail")]
    max_hits: usize,
}

fn default_max_files() -> usize {
    1000
}

/// 体检模组并选择报告格式。
pub(super) async fn inspect(ctx: Invocation<'_>, p: Inspect) -> DmcResult<Value> {
    let report = ctx.core().inspect_instance_mods(&p.instance_id).await?;
    if p.compact {
        result(report.to_redacted_ai_compact_view(ctx.core().redactor()))
    } else {
        result(report)
    }
}

/// 查询内置中文索引。
pub(super) async fn search_zh(ctx: Invocation<'_>, p: SearchZh) -> DmcResult<Value> {
    result(ctx.core().search_zh_mods_local(&p.query, p.limit)?)
}

/// 聚合市场与本地索引。
pub(super) async fn search(ctx: Invocation<'_>, p: ContentSearchRequest) -> DmcResult<Value> {
    result(ctx.core().search_content(&p, ctx.cancel.clone()).await?)
}

/// 列出实例已安装的模组。
pub(super) async fn list_mods(ctx: Invocation<'_>, p: InstanceId) -> DmcResult<Value> {
    result(ctx.core().list_instance_mods(&p.instance_id).await?)
}

/// 在现有写事务中启停模组。
pub(super) async fn toggle_mod(ctx: Invocation<'_>, p: ToggleMod) -> DmcResult<Value> {
    result(
        ctx.core()
            .toggle_instance_mod(&p.instance_id, &p.file_name, p.enable)
            .await?,
    )
}

/// 将指定模组移入回收区。
pub(super) async fn remove_mod(ctx: Invocation<'_>, p: RemoveMod) -> DmcResult<Value> {
    result(
        ctx.core()
            .remove_instance_mod(&p.instance_id, &p.file_name, p.has_remote_source)
            .await?,
    )
}

/// 为缺失前置生成规划。
pub(super) async fn plan_deps(ctx: Invocation<'_>, p: InstanceId) -> DmcResult<Value> {
    result(
        ctx.core()
            .plan_instance_missing_deps(&p.instance_id, ctx.cancel.clone())
            .await?,
    )
}

/// 复核并安装所选前置。
pub(super) async fn install_deps(ctx: Invocation<'_>, p: InstallDeps) -> DmcResult<Value> {
    result(
        ctx.core()
            .apply_instance_missing_deps(&p.instance_id, p.plan, ctx.cancel.clone())
            .await?,
    )
}

/// 规划兼容模组更新。
pub(super) async fn plan_updates(ctx: Invocation<'_>, p: InstanceId) -> DmcResult<Value> {
    result(
        ctx.core()
            .plan_instance_mod_updates(&p.instance_id, ctx.cancel.clone())
            .await?,
    )
}

/// 复核并应用批量更新。
pub(super) async fn update_mods(ctx: Invocation<'_>, p: BatchUpdate) -> DmcResult<Value> {
    result(
        ctx.core()
            .apply_instance_mod_updates(&p.instance_id, p.plan, ctx.cancel.clone())
            .await?,
    )
}

/// 返回已脱敏运行日志和状态。
pub(super) async fn read_log(ctx: Invocation<'_>, p: LogRead) -> DmcResult<Value> {
    let lines = ctx
        .core()
        .read_run_log(&p.instance_id, &p.run_id, p.tail_lines)
        .await?;
    let state = ctx
        .core()
        .db()?
        .get_run(&p.run_id)?
        .filter(|run| run.instance_id == p.instance_id && run.clone_id.is_none())
        .map(|run| run.state);
    Ok(json!({"instance_id": p.instance_id, "run_id": p.run_id, "lines": lines, "state": state}))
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
    if !path.is_absolute()
        || !path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"))
    {
        return Err(DmcError::invalid_params(
            "output_zip_path 必须是绝对 ZIP 路径。",
        ));
    }
    let file = path
        .file_name()
        .ok_or_else(|| DmcError::invalid_params("缺少 ZIP 文件名。"))?;
    let output = if ctx.dispatcher.channel == super::DispatchChannel::OfflineCli {
        path.clone()
    } else {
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
    let bundle = ctx
        .core()
        .export_instance_crash_bundle(&p.instance_id, p.run_id, p.exit_code, &output)
        .await?;
    Ok(json!({"output_zip_path": bundle.output_zip_path, "file_count": bundle.file_count}))
}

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
            .workspace_write(&p.instance_id, &p.rel_path, &p.text)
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
    let root = ctx
        .core()
        .resolve_instance_subdir(id, InstanceSubdirKind::Root)?;
    let risk = evaluate_risk(
        &ctx.request.command,
        RiskTarget::Instance {
            root: &root,
            relative: Some(Path::new(relative)),
            is_clone: false,
        },
    )?;
    ctx.authorize(risk, relative, "更改实例工作区。").await
}
