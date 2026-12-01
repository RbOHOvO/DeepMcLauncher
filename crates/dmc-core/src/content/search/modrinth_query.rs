//! Modrinth v2 搜索响应解析、排序映射与 facets 过滤条件构造。

use std::collections::BTreeMap;

use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::json;

use crate::error::{DmcError, DmcResult};

use super::super::{ContentSearchHit, ContentSearchRequest};
use super::ModrinthVersion;

/// 搜索项目列表响应。
#[derive(Default, Deserialize)]
pub struct SearchResponse {
    /// 当前页项目列表。
    #[serde(default)]
    pub hits: Vec<ContentSearchHit>,
    /// 符合条件的远端总项目数。
    #[serde(default)]
    pub total_hits: usize,
    /// 远端返回的偏移量。
    #[serde(default)]
    pub offset: usize,
    /// 远端返回的页大小。
    #[serde(default)]
    pub limit: usize,
}

fn parse<T: DeserializeOwned>(response: &str) -> DmcResult<T> {
    serde_json::from_str(response)
        .map_err(|_| DmcError::invalid_params("Invalid Modrinth JSON response"))
}

/// 离线解析项目搜索响应。
pub fn parse_modrinth_search_response(response: &str) -> DmcResult<Vec<ContentSearchHit>> {
    Ok(parse::<SearchResponse>(response)?.hits)
}

/// 离线解析项目发布版本列表。
pub fn parse_modrinth_versions_response(response: &str) -> DmcResult<Vec<ModrinthVersion>> {
    parse(response)
}

/// 离线解析以文件哈希为键的版本查询响应。
pub fn parse_modrinth_hash_map(response: &str) -> DmcResult<BTreeMap<String, ModrinthVersion>> {
    parse(response)
}

/// 将筛选排序映射为 Modrinth `index`：综合排序无关键词时采用高人气收藏推荐（对齐 PCL 推荐逻辑），有关键词时按相关性排序。
pub fn resolve_modrinth_index(req: &ContentSearchRequest) -> &'static str {
    match req.sort.as_deref().map(str::trim) {
        Some("downloads") => "downloads",
        Some("updated") => "updated",
        Some("newest") => "newest",
        Some("follows") => "follows",
        _ if req.query.trim().is_empty() => "follows",
        _ => "relevance",
    }
}

/// 判断当前是否为 PCL 风格「无关键词默认综合推荐模组」模式：排除纯前置库，优先展示可玩高人气模组。
fn is_default_mod_recommendation(req: &ContentSearchRequest) -> bool {
    matches!(
        req.sort.as_deref().map(str::trim),
        None | Some("" | "default" | "relevance")
    ) && req.project_type.as_deref() == Some("mod")
        && req.query.trim().is_empty()
        && req.category.as_deref().is_none_or(|c| c.trim().is_empty())
        && req.extra_categories.iter().all(|c| c.trim().is_empty())
}

/// 构造游戏版本、加载器、分类与项目类型之间按 AND 组合的 facets。
pub fn build_modrinth_facets(req: &ContentSearchRequest) -> serde_json::Value {
    let mut f = Vec::new();
    push_facet(&mut f, "versions", &req.mc_version);
    if let Some(loader) = req.loader {
        f.push([format!("categories:{loader}")]);
    }
    push_facet(&mut f, "categories", &req.category);
    for extra in req
        .extra_categories
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        f.push([format!("categories:{extra}")]);
    }
    push_facet(&mut f, "project_type", &req.project_type);
    if is_default_mod_recommendation(req) {
        f.push(["categories!=library".to_owned()]);
    }
    json!(f)
}

fn push_facet(filters: &mut Vec<[String; 1]>, prefix: &str, opt: &Option<String>) {
    if let Some(v) = opt.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        filters.push([format!("{prefix}:{v}")]);
    }
}
