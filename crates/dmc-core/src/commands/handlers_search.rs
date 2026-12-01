//! 将离线中文词典、双源聚合市场搜索与 CurseForge 加密密钥配置接入命令分派器。

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::commands::schema::Empty;
use crate::commands::schema_gui::SetCurseForgeApiKeyParams;
use crate::commands::{check_cancel, schema::result, Invocation};
use crate::content::search::ContentSearchRequest;
use crate::{DmcError, DmcResult};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
/// 中文词典查询与条数上限。
pub(in crate::commands) struct SearchZh {
    query: String,
    #[serde(default = "search_limit")]
    limit: usize,
}

fn search_limit() -> usize {
    10
}

/// 查询内置中文索引。
pub(in crate::commands) async fn search_zh(ctx: Invocation<'_>, p: SearchZh) -> DmcResult<Value> {
    let core = ctx.core().clone();
    tokio::task::spawn_blocking(move || result(core.search_zh_mods_local(&p.query, p.limit)?))
        .await
        .map_err(|err| DmcError::internal(format!("Dictionary search task failed: {err}")))?
}

/// 聚合市场与本地索引（支持 Modrinth 与 CurseForge 双源）。
pub(in crate::commands) async fn search(
    ctx: Invocation<'_>,
    p: ContentSearchRequest,
) -> DmcResult<Value> {
    result(ctx.core().search_content(&p, ctx.cancel.clone()).await?)
}

/// 仅返回 CurseForge API Key 配置布尔态，绝不暴露明文（守住 INV-04）。
pub(in crate::commands) async fn curseforge_key_status(
    ctx: Invocation<'_>,
    _: Empty,
) -> DmcResult<Value> {
    check_cancel(&ctx.cancel)?;
    let core = ctx.core().clone();
    let has_api_key = tokio::task::spawn_blocking(move || core.has_curseforge_api_key())
        .await
        .map_err(|err| DmcError::internal(format!("CurseForge key status task failed: {err}")))??;
    Ok(json!({ "has_api_key": has_api_key }))
}

/// 加密保存或清除 CurseForge API Key，仅返回最新 `{ has_api_key: bool }` 状态。
pub(in crate::commands) async fn set_curseforge_api_key(
    ctx: Invocation<'_>,
    p: SetCurseForgeApiKeyParams,
) -> DmcResult<Value> {
    if let Some(raw) = p
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        ctx.core().redactor().try_register("api_key", raw)?;
    }
    check_cancel(&ctx.cancel)?;
    let core = ctx.core().clone();
    let has_api_key =
        tokio::task::spawn_blocking(move || core.set_curseforge_api_key(p.api_key.as_deref()))
            .await
            .map_err(|err| {
                DmcError::internal(format!("CurseForge key save task failed: {err}"))
            })??;
    Ok(json!({ "has_api_key": has_api_key }))
}
