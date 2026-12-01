//! 将模组体检、列表、依赖规划与变更命令分派到实例服务。

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;

use crate::content::mods::{BatchUpdatePlan, MissingDepResolutionPlan};
use crate::DmcResult;

use super::schema::{result, InstanceId};
use super::Invocation;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
/// 模组体检目标与输出选项。
pub(super) struct Inspect {
    #[serde(alias = "id")]
    instance_id: String,
    #[serde(default)]
    compact: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
/// 单个模组与所需启用状态。
pub(super) struct ToggleMod {
    #[serde(alias = "id")]
    instance_id: String,
    file_name: String,
    #[serde(alias = "enabled")]
    enable: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
/// 待移除模组及远端来源标记。
pub(super) struct RemoveMod {
    #[serde(alias = "id")]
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

/// 体检模组并选择报告格式。
pub(super) async fn inspect(ctx: Invocation<'_>, p: Inspect) -> DmcResult<Value> {
    let report = ctx.core().inspect_instance_mods(&p.instance_id).await?;
    if p.compact {
        result(report.to_redacted_ai_compact_view(ctx.core().redactor()))
    } else {
        result(report)
    }
}

/// 列出实例已安装的模组。
pub(super) async fn list_mods(ctx: Invocation<'_>, p: InstanceId) -> DmcResult<Value> {
    result(ctx.core().list_instance_mods(&p.instance_id).await?)
}

/// 联网补全缺失内嵌图标的模组远端图标。
pub(super) async fn resolve_mod_icons(ctx: Invocation<'_>, p: InstanceId) -> DmcResult<Value> {
    let res = ctx
        .core()
        .resolve_instance_mod_icons(&p.instance_id, ctx.cancel.clone())
        .await?;
    result(res)
}

/// 在现有写事务中启停模组。
pub(super) async fn toggle_mod(ctx: Invocation<'_>, p: ToggleMod) -> DmcResult<Value> {
    let res = ctx
        .core()
        .toggle_instance_mod(&p.instance_id, &p.file_name, p.enable)
        .await?;
    result(res)
}

/// 将指定模组移入回收区。
pub(super) async fn remove_mod(ctx: Invocation<'_>, p: RemoveMod) -> DmcResult<Value> {
    let res = ctx
        .core()
        .remove_instance_mod(&p.instance_id, &p.file_name, p.has_remote_source)
        .await?;
    result(res)
}

/// 为缺失前置生成规划。
pub(super) async fn plan_deps(ctx: Invocation<'_>, p: InstanceId) -> DmcResult<Value> {
    let res = ctx
        .core()
        .plan_instance_missing_deps(&p.instance_id, ctx.cancel.clone())
        .await?;
    result(res)
}

/// 复核并安装所选前置。
pub(super) async fn install_deps(ctx: Invocation<'_>, p: InstallDeps) -> DmcResult<Value> {
    let res = ctx
        .core()
        .apply_instance_missing_deps_with_call_id(
            &p.instance_id,
            p.plan,
            ctx.call_id_owned(),
            ctx.cancel.clone(),
        )
        .await?;
    result(res)
}

/// 规划兼容模组更新。
pub(super) async fn plan_updates(ctx: Invocation<'_>, p: InstanceId) -> DmcResult<Value> {
    let res = ctx
        .core()
        .plan_instance_mod_updates(&p.instance_id, ctx.cancel.clone())
        .await?;
    result(res)
}

/// 复核并应用批量更新。
pub(super) async fn update_mods(ctx: Invocation<'_>, p: BatchUpdate) -> DmcResult<Value> {
    let res = ctx
        .core()
        .apply_instance_mod_updates_with_call_id(
            &p.instance_id,
            p.plan,
            ctx.call_id_owned(),
            ctx.cancel.clone(),
        )
        .await?;
    result(res)
}
