//! 将离线中文词典和聚合市场搜索接入命令分派器。

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;

use crate::commands::{schema::result, Invocation};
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

/// 聚合市场与本地索引。
pub(in crate::commands) async fn search(
    ctx: Invocation<'_>,
    p: ContentSearchRequest,
) -> DmcResult<Value> {
    result(ctx.core().search_content(&p, ctx.cancel.clone()).await?)
}
