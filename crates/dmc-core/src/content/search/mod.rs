//! 中文本地词典与 Modrinth 市场搜索的聚合入口。

/// Modrinth v2 客户端与响应模型。
pub mod modrinth;
/// 内置词典与本地反查。
pub mod zh_index;

use std::collections::BTreeSet;

use futures_util::stream::{self, StreamExt};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::error::{DmcError, DmcResult, ErrorCode};
use crate::storage::{AppDb, ZhModSearchHit};
use crate::types::LoaderKind;

use super::mods::{compute_batch_update_plan, BatchUpdatePlan, InstalledModEntry, ModUpdateItem};

/// 市场客户端、项目类型及响应解析。
pub use modrinth::*;
/// 本地词典导入与检索。
pub use zh_index::*;

/// 市场搜索与兼容性过滤条件。
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ContentSearchRequest {
    /// 用户输入的关键词。
    pub query: String,
    /// Minecraft 版本过滤条件。
    pub mc_version: Option<String>,
    /// 加载器过滤条件。
    pub loader: Option<LoaderKind>,
    /// Modrinth 项目类型（mod / modpack / shader / resourcepack / datapack）。
    pub project_type: Option<String>,
    /// PCL 风格单选内容分类（如 optimization / technology / worldgen）。
    pub category: Option<String>,
    /// 额外分类或引擎标签（如光影引擎 iris / optifine）。
    pub extra_categories: Vec<String>,
    /// 排序方式（default / relevance / downloads / updated / newest / follows）。
    pub sort: Option<String>,
    /// 分页偏移（从 0 开始）。
    pub offset: usize,
    /// 每页返回多少条项目记录。
    pub limit: usize,
}

impl Default for ContentSearchRequest {
    fn default() -> Self {
        Self {
            query: String::new(),
            mc_version: None,
            loader: None,
            project_type: None,
            category: None,
            extra_categories: Vec::new(),
            sort: None,
            offset: 0,
            limit: 20,
        }
    }
}

/// 一个市场项目及其可选的词典扩展信息。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ContentSearchHit {
    /// Modrinth 稳定项目 ID。
    pub project_id: String,
    /// Modrinth 项目标识。
    #[serde(default, deserialize_with = "modrinth::nullable_text")]
    pub slug: String,
    /// 展示标题，词典命中后为双语。
    pub title: String,
    /// 项目简介。
    #[serde(default)]
    pub description: String,
    /// Modrinth 项目类型。
    #[serde(default)]
    pub project_type: String,
    /// 项目下载数。
    #[serde(default)]
    pub downloads: u64,
    /// 项目收藏关注数。
    #[serde(default)]
    pub follows: u64,
    /// 展示分类与加载器标签。
    #[serde(default)]
    pub display_categories: Vec<String>,
    /// 声明适配的 Minecraft 版本列表。
    #[serde(default)]
    pub versions: Vec<String>,
    /// 最近更新时间（ISO 8601）。
    #[serde(default)]
    pub date_modified: Option<String>,
    /// 项目图标地址。
    #[serde(default)]
    pub icon_url: Option<String>,
    /// 已核对的 MC 百科页面。
    #[serde(default)]
    pub mcmod_url: Option<String>,
}

/// 市场搜索结果、本地词典命中、分页总数及远端连接状态。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ContentSearchOutcome {
    /// 去重后的当前页 Modrinth 项目。
    pub hits: Vec<ContentSearchHit>,
    /// 本地词典候选，未验证远端兼容性。
    pub local_hits: Vec<ZhModSearchHit>,
    /// 至少一次市场查询因网络错误未完成。
    pub offline: bool,
    /// 远端或聚合后的总命中数（用于分页切页）。
    #[serde(default)]
    pub total_hits: usize,
    /// 本次分页偏移。
    #[serde(default)]
    pub offset: usize,
    /// 本次每页条数。
    #[serde(default)]
    pub limit: usize,
}

const MAX_LOCAL_SLUG_FANOUT: usize = 5;
const SEARCH_FANOUT_CONCURRENCY: usize = 4;

/// 先反查本地中文/拼音词条、再按有界并发查询市场，支持分页与断网保留本地结果。
pub async fn search_content_with_zh_index(
    db: &AppDb,
    client: &ModrinthClient,
    req: &ContentSearchRequest,
    cancel: CancellationToken,
) -> DmcResult<ContentSearchOutcome> {
    check_cancel(&cancel)?;
    let limit = req.limit.min(100);
    let trimmed = req.query.trim();
    let local_hits = if !trimmed.is_empty() {
        let query = trimmed.to_owned();
        let db = db.clone();
        tokio::task::spawn_blocking(move || search_zh_local(&db, &query, limit.max(20)))
            .await
            .map_err(|err| DmcError::internal(format!("词典查询任务失败: {err}")))??
    } else {
        Vec::new()
    };
    let mut queries = Vec::new();
    let mut seen_queries = BTreeSet::new();
    for hit in &local_hits {
        let candidate = hit.modrinth_slug.as_deref().unwrap_or(&hit.en_name);
        if seen_queries.insert(candidate.to_ascii_lowercase()) {
            queries.push(candidate.to_owned());
            if queries.len() >= MAX_LOCAL_SLUG_FANOUT {
                break;
            }
        }
    }
    if queries.is_empty()
        || (!contains_cjk(trimmed)
            && !trimmed.is_empty()
            && seen_queries.insert(trimmed.to_ascii_lowercase()))
    {
        queries.push(req.query.clone());
    }
    // 翻页（offset > 0）时直接按主查询向远端分页，避免多词扇出造成页间重复。
    if req.offset > 0 && queries.len() > 1 {
        queries.truncate(1);
    }
    let single_query = queries.len() == 1;
    let mut outcome = ContentSearchOutcome {
        hits: Vec::new(),
        local_hits: Vec::new(),
        offline: false,
        total_hits: 0,
        offset: req.offset,
        limit,
    };
    let mut batches: Vec<_> = stream::iter(queries.into_iter().enumerate())
        .map(|(idx, query)| {
            let lookup = ContentSearchRequest {
                query: query.clone(),
                offset: if single_query { req.offset } else { 0 },
                limit,
                ..req.clone()
            };
            let cancel = cancel.clone();
            async move {
                let res = client.search_projects_page(&lookup, cancel).await;
                (idx, query, res)
            }
        })
        .buffer_unordered(SEARCH_FANOUT_CONCURRENCY)
        .collect()
        .await;
    batches.sort_by_key(|(idx, _, _)| *idx);
    for (_, query, res) in batches {
        match res {
            Ok(mut page) => {
                if single_query {
                    outcome.total_hits = page.total_hits.max(page.hits.len());
                } else {
                    outcome.total_hits = outcome.total_hits.max(page.total_hits);
                }
                if !query.trim().is_empty() {
                    page.hits
                        .sort_by_key(|hit| !hit.slug.eq_ignore_ascii_case(&query));
                }
                outcome.hits.extend(page.hits);
            }
            Err(error) if error.code == ErrorCode::NetworkError => {
                outcome.offline = true;
            }
            Err(error) => return Err(error),
        }
    }
    check_cancel(&cancel)?;
    let mut seen = BTreeSet::new();
    outcome
        .hits
        .retain(|hit| seen.insert(hit.project_id.clone()));
    if !local_hits.is_empty() {
        // 把词典明确命中的项目排在各关键词的模糊匹配之前。
        let slugs: BTreeSet<_> = local_hits
            .iter()
            .filter_map(|hit| hit.modrinth_slug.as_deref())
            .collect();
        outcome
            .hits
            .sort_by_key(|hit| !slugs.contains(hit.slug.as_str()));
    }
    if !single_query {
        outcome.total_hits = outcome.hits.len();
    }
    outcome.hits.truncate(limit);
    if !outcome.hits.is_empty() {
        let db = db.clone();
        let mut hits = outcome.hits;
        outcome.hits = tokio::task::spawn_blocking(move || {
            enrich_hits_with_zh_index(&db, &mut hits)?;
            Ok::<_, DmcError>(hits)
        })
        .await
        .map_err(|err| DmcError::internal(format!("词典批查任务失败: {err}")))??;
    }
    outcome.local_hits = local_hits;
    Ok(outcome)
}

/// 检查取消状态。
pub(crate) fn check_cancel(cancel: &CancellationToken) -> DmcResult<()> {
    if cancel.is_cancelled() {
        return Err(DmcError::cancelled("Modrinth operation cancelled"));
    }
    Ok(())
}

#[cfg(test)]
mod tests;

/// 校验可公开存储的下载 URL。
pub(crate) fn public_mod_url(input: &str) -> bool {
    url::Url::parse(input).is_ok_and(|url| {
        url.scheme() == "https"
            && url.host().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
    })
}

/// 批量识别已安装模组并查询实例兼容更新。
pub async fn plan_batch_mod_updates_zero_ai(
    installed: &[InstalledModEntry],
    loader: LoaderKind,
    mc_version: &str,
    client: &ModrinthClient,
    cancel: CancellationToken,
) -> DmcResult<BatchUpdatePlan> {
    let hashes: Vec<_> = installed.iter().map(|entry| entry.sha512.clone()).collect();
    let current = client
        .lookup_versions_by_hashes(&hashes, cancel.clone())
        .await?;
    let known: Vec<_> = current
        .keys()
        .filter(|hash| hashes.contains(hash))
        .cloned()
        .collect();
    let mut latest = client
        .lookup_latest_updates(&known, &[loader], &[mc_version.into()], cancel)
        .await?;
    latest.retain(|_, version| version.supports(loader, mc_version));
    Ok(compute_batch_update_plan(installed, &current, &latest))
}

/// 解析版本发布时间。
pub(crate) fn published(
    version: &ModrinthVersion,
) -> Option<chrono::DateTime<chrono::FixedOffset>> {
    chrono::DateTime::parse_from_rfc3339(&version.date_published).ok()
}

/// 提取旧文件的公开下载来源。
pub(crate) fn old_remote(item: &ModUpdateItem) -> Option<String> {
    modrinth::current_file(&item.current, &item.installed.sha512)
        .filter(|f| modrinth::downloadable(f))
        .map(|f| f.url.clone())
}
