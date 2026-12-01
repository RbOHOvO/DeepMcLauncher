//! Modrinth 与 CurseForge 双源并行市场搜索与中文词典反查调度。

#[path = "aggregate_merge.rs"]
mod merge;

use std::collections::BTreeSet;

use futures_util::stream::{self, StreamExt};
use tokio_util::sync::CancellationToken;

use crate::error::{DmcError, DmcResult, ErrorCode};
use crate::storage::{AppDb, ZhModSearchHit};

use self::merge::{fetch_and_merge_dual_source, search_curseforge_window};
#[path = "aggregate_prefix.rs"]
mod prefix;
use super::bbsmc::{rank_bbsmc, search_bbsmc_page};
use super::curseforge::CurseForgeClient;
use super::modrinth::ModrinthClient;
use super::zh_index::{contains_cjk, enrich_hits_with_zh_index, search_zh_local};
use super::{check_cancel, ContentSearchHit, ContentSearchOutcome, ContentSearchRequest};

pub(super) const MAX_LOCAL_SLUG_FANOUT: usize = 5;
const SEARCH_FANOUT_CONCURRENCY: usize = 4;

/// 归一化来源选择（`all` / `modrinth` / `curseforge` / `bbsmc`）。
pub(super) fn normalized_source(raw: Option<&str>) -> &'static str {
    match raw.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        Some("modrinth") => "modrinth",
        Some("curseforge") => "curseforge",
        Some("bbsmc") => "bbsmc",
        _ => "all",
    }
}

/// 聚合本地中文词典、Modrinth 与可选 CurseForge 市场搜索（保留原 5 参签名兼容测试）。
pub async fn search_content_aggregated(
    db: &AppDb,
    modrinth: &ModrinthClient,
    curseforge: Option<&CurseForgeClient>,
    req: &ContentSearchRequest,
    cancel: CancellationToken,
) -> DmcResult<ContentSearchOutcome> {
    search_content_aggregated_with_bbsmc(db, modrinth, curseforge, None, req, cancel).await
}

/// 聚合本地中文词典、Modrinth、CurseForge 与可选 BBSMC 中文市场搜索。
pub async fn search_content_aggregated_with_bbsmc(
    db: &AppDb,
    modrinth: &ModrinthClient,
    curseforge: Option<&CurseForgeClient>,
    bbsmc: Option<&ModrinthClient>,
    req: &ContentSearchRequest,
    cancel: CancellationToken,
) -> DmcResult<ContentSearchOutcome> {
    check_cancel(&cancel)?;
    let limit = req.limit.min(100);
    let source = normalized_source(req.source.as_deref());
    let cf_configured = curseforge.is_some();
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

    if source == "curseforge" && curseforge.is_none() {
        return Ok(ContentSearchOutcome {
            hits: Vec::new(),
            local_hits,
            offline: false,
            total_hits: 0,
            reachable_total: Some(0),
            offset: req.offset,
            limit,
            curseforge_configured: false,
            curseforge_notice: Some(
                "未配置 CurseForge API Key，请前往「设置 → 下载网络」开启镜像源或加密配置 API Key。"
                    .to_owned(),
            ),
        });
    }

    // 两个上游协议都需要正数页长才返回总数。只查计数时探测首页一条，
    // 响应仍使用调用方的 offset/limit；深页偏移不能让计数探测超出上游窗口。
    let count_probe = (limit == 0).then(|| ContentSearchRequest {
        offset: 0,
        limit: 1,
        ..req.clone()
    });
    let source_req = count_probe.as_ref().unwrap_or(req);
    if source == "bbsmc" {
        let (mut hits, total_hits, offline) = match bbsmc {
            Some(client) => search_bbsmc_page(client, source_req, cancel.clone()).await?,
            None => (Vec::new(), 0, false),
        };
        hits.truncate(limit);
        if !hits.is_empty() {
            let db = db.clone();
            hits = tokio::task::spawn_blocking(move || {
                enrich_hits_with_zh_index(&db, &mut hits)?;
                Ok::<_, DmcError>(hits)
            })
            .await
            .map_err(|err| DmcError::internal(format!("词典批查任务失败: {err}")))??;
        }
        return Ok(ContentSearchOutcome {
            hits,
            local_hits,
            offline,
            total_hits,
            reachable_total: Some(total_hits),
            offset: req.offset,
            limit,
            curseforge_configured: cf_configured,
            curseforge_notice: None,
        });
    }

    let use_modrinth = source == "modrinth" || source == "all";
    let cf_client = (source == "curseforge" || source == "all")
        .then_some(curseforge)
        .flatten();
    let prefer_prefix = source == "all" && contains_cjk(trimmed);
    let prefix = match bbsmc.filter(|_| prefer_prefix) {
        Some(client) => prefix::load(db, client, req, &cancel).await?,
        None => prefix::CommunityPrefix::default(),
    };
    let (mut community_hits, main_offset) = prefix.window(req.offset, limit);
    let main_limit = limit - community_hits.len();
    let primary_req = ContentSearchRequest {
        offset: if main_limit == 0 { 0 } else { main_offset },
        limit: main_limit.max(1),
        ..req.clone()
    };
    let source_req = &primary_req;
    let query_bbsmc_sidecar = source == "all"
        && !prefer_prefix
        && req.offset == 0
        && !trimmed.is_empty()
        && req.project_type.as_deref() == Some("modpack");
    let main_fut = async {
        match (use_modrinth, cf_client) {
            (true, Some(cf_client)) => {
                fetch_and_merge_dual_source(
                    modrinth,
                    cf_client,
                    source_req,
                    main_limit,
                    &local_hits,
                    &cancel,
                )
                .await
            }
            (true, None) => {
                let p = search_modrinth_branch(modrinth, source_req, &local_hits, cancel.clone())
                    .await?;
                Ok((
                    p.hits.into_iter().take(main_limit).collect(),
                    p.total_hits,
                    p.offline,
                    None,
                ))
            }
            (false, Some(cf_client)) => {
                let p = search_curseforge_window(
                    cf_client,
                    source_req,
                    source_req.offset,
                    source_req.limit.min(100),
                    &local_hits,
                    cancel.clone(),
                )
                .await?;
                Ok((
                    p.hits.into_iter().take(main_limit).collect(),
                    p.total_hits,
                    p.offline,
                    p.notice,
                ))
            }
            (false, None) => Ok((Vec::new(), 0, false, None)),
        }
    };
    let bbsmc_fut = async {
        match (query_bbsmc_sidecar, bbsmc) {
            (true, Some(client)) => {
                match search_bbsmc_page(client, source_req, cancel.clone()).await {
                    Ok((hits, total, _)) => (hits, total),
                    Err(_) => (Vec::new(), 0),
                }
            }
            _ => (Vec::new(), 0),
        }
    };
    let (main_res, (bbsmc_hits, bbsmc_total)) = tokio::join!(main_fut, bbsmc_fut);
    let (mut hits, mut total_hits, mut offline, curseforge_notice) = main_res?;
    let primary_total = total_hits;
    if !bbsmc_hits.is_empty() {
        hits.extend(rank_bbsmc(bbsmc_hits, trimmed));
        hits.truncate(limit);
        total_hits = total_hits.saturating_add(bbsmc_total).max(hits.len());
        offline = false;
    }
    total_hits = total_hits.saturating_add(prefix.total);
    if !community_hits.is_empty() {
        community_hits.append(&mut hits);
        hits = community_hits;
        offline = false;
    }
    check_cancel(&cancel)?;

    if !hits.is_empty() {
        let db = db.clone();
        hits = tokio::task::spawn_blocking(move || {
            enrich_hits_with_zh_index(&db, &mut hits)?;
            Ok::<_, DmcError>(hits)
        })
        .await
        .map_err(|err| DmcError::internal(format!("词典批查任务失败: {err}")))??;
    }

    let reachable_total = merge::reachable_total(
        primary_total,
        use_modrinth && cf_client.is_some(),
        hits.len().saturating_sub(prefix.hits.len()),
    )
    .saturating_add(prefix.hits.len());
    Ok(ContentSearchOutcome {
        hits,
        local_hits,
        offline,
        total_hits,
        reachable_total: Some(reachable_total),
        offset: req.offset,
        limit,
        curseforge_configured: cf_configured,
        curseforge_notice,
    })
}

#[derive(Default)]
pub(super) struct SourcePage {
    pub(super) hits: Vec<ContentSearchHit>,
    pub(super) total_hits: usize,
    pub(super) offline: bool,
    pub(super) notice: Option<String>,
}

pub(super) async fn search_modrinth_window(
    client: &ModrinthClient,
    base_req: &ContentSearchRequest,
    start_offset: usize,
    wanted: usize,
    local_hits: &[ZhModSearchHit],
    cancel: CancellationToken,
) -> DmcResult<SourcePage> {
    let mut combined = SourcePage::default();
    let mut cur_offset = start_offset;
    let mut remaining = wanted;
    while remaining > 0 {
        let step = remaining.min(100);
        let sub_req = ContentSearchRequest {
            offset: cur_offset,
            limit: step,
            ..base_req.clone()
        };
        let chunk = search_modrinth_branch(client, &sub_req, local_hits, cancel.clone()).await?;
        combined.total_hits = combined.total_hits.max(chunk.total_hits);
        combined.offline |= chunk.offline;
        let got = chunk.hits.len();
        combined.hits.extend(chunk.hits);
        cur_offset += got;
        remaining = remaining.saturating_sub(got);
        if got < step || cur_offset >= combined.total_hits {
            break;
        }
    }
    let mut seen = BTreeSet::new();
    combined.hits.retain(|h| seen.insert(h.project_id.clone()));
    Ok(combined)
}

async fn search_modrinth_branch(
    client: &ModrinthClient,
    req: &ContentSearchRequest,
    local_hits: &[ZhModSearchHit],
    cancel: CancellationToken,
) -> DmcResult<SourcePage> {
    let limit = req.limit.min(100);
    let trimmed = req.query.trim();
    let mut queries = Vec::new();
    let mut seen_queries = BTreeSet::new();
    for hit in local_hits {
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
    if req.offset > 0 && queries.len() > 1 {
        queries.truncate(1);
    }
    let single_query = queries.len() == 1;
    let mut page = SourcePage::default();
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
            Ok(mut batch) => {
                if single_query {
                    page.total_hits = batch.total_hits.max(batch.hits.len());
                } else {
                    page.total_hits = page.total_hits.max(batch.total_hits);
                }
                if !query.trim().is_empty() {
                    batch
                        .hits
                        .sort_by_key(|hit| !hit.slug.eq_ignore_ascii_case(&query));
                }
                page.hits.extend(batch.hits);
            }
            Err(error) if error.code == ErrorCode::NetworkError => {
                page.offline = true;
            }
            Err(error) => return Err(error),
        }
    }
    let mut seen = BTreeSet::new();
    page.hits.retain(|hit| seen.insert(hit.project_id.clone()));
    if !local_hits.is_empty() {
        let slugs: BTreeSet<_> = local_hits
            .iter()
            .filter_map(|hit| hit.modrinth_slug.as_deref())
            .collect();
        page.hits
            .sort_by_key(|hit| !slugs.contains(hit.slug.as_str()));
    }
    if !single_query {
        page.total_hits = page.hits.len();
    }
    Ok(page)
}

#[cfg(test)]
#[path = "aggregate_tests.rs"]
mod tests;
