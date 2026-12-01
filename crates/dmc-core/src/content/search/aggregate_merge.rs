//! 双源搜索结果增量流式二路归并与深翻页零倒退/零重项算法。

use std::cmp::Ordering;
use std::collections::{BTreeSet, VecDeque};

use super::super::curseforge::{class_id_for_type, project_type_for_class_id, CurseForgeClient};
use super::super::modrinth::ModrinthClient;
use super::super::zh_index::contains_cjk;
use super::super::{ContentSearchHit, ContentSearchRequest};
use super::{search_modrinth_window, SourcePage, MAX_LOCAL_SLUG_FANOUT};
use crate::error::{DmcResult, ErrorCode};
use crate::storage::ZhModSearchHit;
use tokio_util::sync::CancellationToken;

const STREAM_CHUNK: usize = 100;
/// 每一页都需从双源表头归并到目标位置，用窗口限制深翻页的网络请求数。
const MAX_STREAM_MERGE_END: usize = 2_000;

/// BBSMC 只补首页，不为后续页提供游标；因此只有实际展示过的首页条目能扩展可达范围。
pub(super) fn reachable_total(
    primary_total: usize,
    dual_source: bool,
    visible_hits: usize,
) -> usize {
    let primary_window = if dual_source {
        primary_total.min(MAX_STREAM_MERGE_END)
    } else {
        primary_total
    };
    primary_window.max(visible_hits)
}

/// 双源聚合拉取并执行稳定二路流式切页：
/// - `limit == 0` 时对任意 `offset` 仅拉最小元数据并精确返回双源 `total_hits`；
/// - `offset + limit <= 2_000` 时采用按需块填充（`STREAM_CHUNK = 100`）二路游标归并，
///   仅在获胜源缓冲耗尽时续拉该源下一块，保证 `downloads` / `updated` / `newest` 与默认相关性排序跨任意页零倒退、零重复、零跳项。
pub(super) async fn fetch_and_merge_dual_source(
    modrinth: &ModrinthClient,
    cf_client: &CurseForgeClient,
    req: &ContentSearchRequest,
    limit: usize,
    local_hits: &[ZhModSearchHit],
    cancel: &CancellationToken,
) -> DmcResult<(Vec<ContentSearchHit>, usize, bool, Option<String>)> {
    // 空页和窗口外请求只需远端总数，不必拉取、排序整块结果。
    if limit == 0 || req.offset >= MAX_STREAM_MERGE_END {
        let (mr_res, cf_res) = tokio::join!(
            search_modrinth_window(modrinth, req, 0, 1, local_hits, cancel.clone()),
            search_curseforge_window(cf_client, req, 0, 1, local_hits, cancel.clone()),
        );
        let (mr_page, cf_page) = (mr_res?, cf_res?);
        return Ok((
            Vec::new(),
            mr_page.total_hits.saturating_add(cf_page.total_hits),
            mr_page.offline && cf_page.offline,
            cf_page.notice,
        ));
    }

    let target_end = req.offset.saturating_add(limit);
    let init_len = target_end.clamp(1, STREAM_CHUNK);
    let (mr_res, cf_res) = tokio::join!(
        search_modrinth_window(modrinth, req, 0, init_len, local_hits, cancel.clone()),
        search_curseforge_window(cf_client, req, 0, init_len, local_hits, cancel.clone()),
    );
    let mr_first: SourcePage = mr_res?;
    let cf_first: SourcePage = cf_res?;
    let total = mr_first.total_hits.saturating_add(cf_first.total_hits);
    let offline = mr_first.offline && cf_first.offline;
    let notice = cf_first.notice.clone();

    if req.offset >= total {
        return Ok((Vec::new(), total, offline, notice));
    }
    let effective_end = target_end.min(MAX_STREAM_MERGE_END);

    // 每个游标记录该源已拉取的条数，emitted 只计归并时已取出的条数。
    // 缓冲区仍有候选时推进另一源的远端游标会跳项，因此只为已耗空的源续拉。
    let mut mr_next_off = mr_first.hits.len();
    let mut cf_next_off = cf_first.hits.len();
    let mr_total = mr_first.total_hits;
    let cf_total = cf_first.total_hits;
    let mut mr_exhausted = mr_first.hits.is_empty() || mr_next_off >= mr_total;
    let mut cf_exhausted = cf_first.hits.is_empty() || cf_next_off >= cf_total;
    let mut mr_buf: VecDeque<ContentSearchHit> = mr_first.hits.into();
    let mut cf_buf: VecDeque<ContentSearchHit> = cf_first.hits.into();

    let sort_mode = req.sort.as_deref().map(str::trim);
    let mut out = Vec::with_capacity(limit);
    let mut emitted = 0usize;
    let mut next_interleave_cf = false;

    while emitted < effective_end {
        if mr_buf.is_empty() && !mr_exhausted {
            let need = (effective_end - emitted).clamp(1, STREAM_CHUNK);
            let page = search_modrinth_window(
                modrinth,
                req,
                mr_next_off,
                need,
                local_hits,
                cancel.clone(),
            )
            .await?;
            if page.hits.is_empty() {
                mr_exhausted = true;
            } else {
                mr_next_off += page.hits.len();
                if mr_next_off >= mr_total {
                    mr_exhausted = true;
                }
                mr_buf.extend(page.hits);
            }
        }
        if cf_buf.is_empty() && !cf_exhausted {
            let need = (effective_end - emitted).clamp(1, STREAM_CHUNK);
            let page = search_curseforge_window(
                cf_client,
                req,
                cf_next_off,
                need,
                local_hits,
                cancel.clone(),
            )
            .await?;
            if page.hits.is_empty() {
                cf_exhausted = true;
            } else {
                cf_next_off += page.hits.len();
                if cf_next_off >= cf_total {
                    cf_exhausted = true;
                }
                cf_buf.extend(page.hits);
            }
        }

        let pick_mr = match (mr_buf.front(), cf_buf.front()) {
            (None, None) => break,
            (Some(_), None) => true,
            (None, Some(_)) => false,
            (Some(mr_head), Some(cf_head)) => match sort_mode {
                Some("downloads") => cmp_downloads(mr_head, cf_head) != Ordering::Greater,
                Some("updated" | "newest") => cmp_modified(mr_head, cf_head) != Ordering::Greater,
                _ => !next_interleave_cf,
            },
        };

        let chosen = if pick_mr {
            next_interleave_cf = true;
            mr_buf.pop_front()
        } else {
            next_interleave_cf = false;
            cf_buf.pop_front()
        };
        let Some(hit) = chosen else {
            break;
        };
        if emitted >= req.offset {
            out.push(hit);
        }
        emitted += 1;
    }

    Ok((out, total, offline, notice))
}

fn cmp_downloads(a: &ContentSearchHit, b: &ContentSearchHit) -> Ordering {
    b.downloads
        .cmp(&a.downloads)
        .then_with(|| a.project_id.cmp(&b.project_id))
}

fn cmp_modified(a: &ContentSearchHit, b: &ContentSearchHit) -> Ordering {
    b.date_modified
        .cmp(&a.date_modified)
        .then_with(|| a.project_id.cmp(&b.project_id))
}

/// 按窗口分页查询 CurseForge（首页自动结合中文词典直查精确项目编号）。
pub(super) async fn search_curseforge_window(
    client: &CurseForgeClient,
    base_req: &ContentSearchRequest,
    start_offset: usize,
    wanted: usize,
    local_hits: &[ZhModSearchHit],
    cancel: CancellationToken,
) -> DmcResult<SourcePage> {
    let mut page = SourcePage::default();
    let trimmed = base_req.query.trim();
    let wanted_type =
        project_type_for_class_id(Some(class_id_for_type(base_req.project_type.as_deref())));

    let direct_ids: Vec<u64> = if start_offset == 0 && !local_hits.is_empty() {
        local_hits
            .iter()
            .filter_map(|h| h.curseforge_id.and_then(|id| u64::try_from(id).ok()))
            .take(MAX_LOCAL_SLUG_FANOUT)
            .collect()
    } else {
        Vec::new()
    };
    if !direct_ids.is_empty() {
        match client.get_mods_by_ids(&direct_ids, cancel.clone()).await {
            Ok(mods) => {
                for hit in mods {
                    if hit.project_type != wanted_type {
                        continue;
                    }
                    if let Some(mc) = base_req
                        .mc_version
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        if !hit.versions.is_empty() && !hit.versions.iter().any(|v| v == mc) {
                            continue;
                        }
                    }
                    page.hits.push(hit);
                }
            }
            Err(err) if err.code == ErrorCode::AuthFailed => {
                page.notice = Some(err.message);
                return Ok(page);
            }
            Err(err) if err.code == ErrorCode::NetworkError => {
                page.offline = true;
            }
            Err(err) => return Err(err),
        }
    }

    let search_query = if contains_cjk(trimmed) {
        local_hits
            .first()
            .map(|h| h.en_name.clone())
            .unwrap_or_else(|| trimmed.to_owned())
    } else {
        trimmed.to_owned()
    };

    let mut cur_offset = start_offset;
    let mut remaining = wanted;
    while remaining > 0 {
        let step = remaining.min(50);
        let cf_req = ContentSearchRequest {
            query: search_query.clone(),
            offset: cur_offset,
            limit: step,
            ..base_req.clone()
        };
        match client.search_projects_page(&cf_req, cancel.clone()).await {
            Ok(batch) => {
                page.total_hits = page.total_hits.max(batch.total_hits.max(batch.hits.len()));
                let got = batch.hits.len();
                page.hits.extend(batch.hits);
                cur_offset += got;
                remaining = remaining.saturating_sub(got);
                if got < step || cur_offset >= page.total_hits {
                    break;
                }
            }
            Err(err) if err.code == ErrorCode::AuthFailed => {
                page.notice = Some(err.message);
                break;
            }
            Err(err) if err.code == ErrorCode::NetworkError => {
                page.offline = true;
                page.notice =
                    Some("CurseForge 连接暂时不可用，已优先展示可用来源结果。".to_owned());
                break;
            }
            Err(err) => return Err(err),
        }
    }

    let mut seen = BTreeSet::new();
    page.hits.retain(|hit| seen.insert(hit.project_id.clone()));
    page.total_hits = page.total_hits.max(page.hits.len());
    Ok(page)
}
