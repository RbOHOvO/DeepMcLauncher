//! 将统一市场过滤条件映射为 CurseForge 查询，同时在上游索引窗口内保留最后一页可访问结果。

use tokio_util::sync::CancellationToken;

use crate::error::DmcResult;

use super::super::modrinth::SearchResponse;
use super::super::{check_cancel, ContentSearchHit, ContentSearchRequest};
use super::types::{CfEnvelope, CfMod};
use super::{
    category_id_for, class_id_for_type, map_mod_to_hit, mod_loader_type, project_type_for_class_id,
    resolve_curseforge_sort, CurseForgeClient, CF_CLASS_MOD, CF_CLASS_MODPACK,
    CURSEFORGE_MINECRAFT_GAME_ID, MAX_CF_PAGE_SIZE,
};

const MAX_CF_INDEX_WINDOW: usize = 10_000;

impl CurseForgeClient {
    /// 按分区、游戏版本、加载器、分类、排序与分页条件查询 CurseForge 项目。
    pub async fn search_projects_page(
        &self,
        req: &ContentSearchRequest,
        cancel: CancellationToken,
    ) -> DmcResult<SearchResponse> {
        check_cancel(&cancel)?;
        // 末页可能横跨 CurseForge 的 10,000 条窗口，保留窗口内可读的尾部。
        let page_size = req
            .limit
            .min(MAX_CF_PAGE_SIZE)
            .min(MAX_CF_INDEX_WINDOW.saturating_sub(req.offset));
        if page_size == 0 {
            return Ok(SearchResponse::default());
        }
        let class_id = class_id_for_type(req.project_type.as_deref());
        let fallback_type = project_type_for_class_id(Some(class_id));
        let mut params = vec![
            ("gameId", CURSEFORGE_MINECRAFT_GAME_ID.to_string()),
            ("classId", class_id.to_string()),
            ("sortField", resolve_curseforge_sort(req).to_string()),
            ("sortOrder", "desc".to_owned()),
            ("index", req.offset.to_string()),
            ("pageSize", page_size.to_string()),
        ];
        if !req.query.trim().is_empty() {
            params.push(("searchFilter", req.query.trim().to_owned()));
        }
        if let Some(v) = req
            .mc_version
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            params.push(("gameVersion", v.to_owned()));
        }
        if matches!(class_id, CF_CLASS_MOD | CF_CLASS_MODPACK) {
            if let Some(lid) = req.loader.and_then(mod_loader_type) {
                params.push(("modLoaderType", lid.to_string()));
            }
        }
        if let Some(cid) = category_id_for(class_id, req.category.as_deref()) {
            params.push(("categoryId", cid.to_string()));
        }
        let request = self
            .http
            .get(self.endpoint(&["mods", "search"])?)
            .query(&params);
        let env: CfEnvelope<Vec<CfMod>> = self.send(request, cancel).await?;
        let pagination = env.pagination.unwrap_or_default();
        let hits: Vec<ContentSearchHit> = env
            .data
            .into_iter()
            .map(|i| map_mod_to_hit(i, fallback_type))
            .collect();
        let capped_total = pagination
            .total_count
            .min(MAX_CF_INDEX_WINDOW)
            .max(hits.len());
        Ok(SearchResponse {
            hits,
            total_hits: capped_total,
            offset: pagination.index,
            limit: pagination.page_size.max(page_size),
        })
    }
}
