//! 应用层 BBSMC 中文市场客户端与二级缓存查询入口（项目详情与版本列表，无需 API Key）。

use std::time::Duration;

use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use super::meta_cache::MetaCache;
use super::AppCore;
use crate::content::search::{
    bbsmc_project_page_url, parse_bbsmc_id, tag_bbsmc_version, ModrinthClient, ModrinthVersion,
    BBSMC_API_BASE_URL,
};
use crate::error::{DmcError, DmcResult};
use crate::types::LoaderKind;

const BBSMC_PROJECT_TTL: Duration = Duration::from_secs(600);
const BBSMC_VERSIONS_TTL: Duration = Duration::from_secs(300);

impl AppCore {
    /// 用当前全局网络配置构造 BBSMC 中文市场客户端（兼容 Modrinth v2 协议，支持代理热更新）。
    pub fn bbsmc_client(&self) -> ModrinthClient {
        ModrinthClient::with_base_url(self.net_client.current_http(), BBSMC_API_BASE_URL)
    }

    /// 带二级缓存的 BBSMC 项目详情查询（自动剥离 `bbsmc:` 前缀并补齐官网详情页链接）。
    pub async fn get_bbsmc_project_cached(
        &self,
        id_or_slug: &str,
        cancel: CancellationToken,
    ) -> DmcResult<Value> {
        let clean = parse_bbsmc_id(id_or_slug)
            .ok_or_else(|| DmcError::invalid_params("BBSMC 项目标识无效。"))?
            .to_owned();
        let key = format!("bbsmc_project:{}", clean.to_ascii_lowercase());
        let core = self.clone();
        let lookup = clean.clone();
        self.meta_cache()
            .get_or_fetch_json(
                self.db_opt(),
                &key,
                BBSMC_PROJECT_TTL,
                false,
                &cancel,
                |_| true,
                move |leader_cancel| async move {
                    let project = core
                        .bbsmc_client()
                        .get_project(&lookup, leader_cancel)
                        .await?;
                    let slug = if project.slug.trim().is_empty() {
                        project.id.clone()
                    } else {
                        project.slug.clone()
                    };
                    let website_url = bbsmc_project_page_url(&project.project_type, &slug);
                    Ok(json!({
                        "id": format!("bbsmc:{}", project.id),
                        "source": "bbsmc",
                        "slug": slug,
                        "title": project.title,
                        "display_title": project.title,
                        "project_type": project.project_type,
                        "description": project.description,
                        "website_url": website_url,
                        "icon_url": project.icon_url,
                    }))
                },
            )
            .await
    }

    fn bbsmc_versions_cache_key(
        clean_id: &str,
        loaders: &[LoaderKind],
        game_versions: &[String],
    ) -> DmcResult<String> {
        let canonical =
            serde_json::to_string(&(clean_id.to_ascii_lowercase(), loaders, game_versions))?;
        Ok(MetaCache::hash_key("bbsmc_versions:", &canonical))
    }

    /// 带二级缓存与单飞合并的 BBSMC 项目发布版本查询（自动标注直链 / CurseForge / 网盘外部链接属性）。
    pub async fn list_bbsmc_versions_cached(
        &self,
        id_or_slug: &str,
        loaders: &[LoaderKind],
        game_versions: &[String],
        cancel: CancellationToken,
    ) -> DmcResult<Vec<ModrinthVersion>> {
        let clean = parse_bbsmc_id(id_or_slug)
            .ok_or_else(|| DmcError::invalid_params("BBSMC 项目标识无效。"))?
            .to_owned();
        let key = Self::bbsmc_versions_cache_key(&clean, loaders, game_versions)?;
        let core = self.clone();
        let loaders_owned = loaders.to_vec();
        let games_owned = game_versions.to_vec();
        self.meta_cache()
            .get_or_fetch_json(
                self.db_opt(),
                &key,
                BBSMC_VERSIONS_TTL,
                false,
                &cancel,
                |_| true,
                move |leader_cancel| async move {
                    // BBSMC 版本列表不总是完整支持 query 过滤参数，统一拉全量并在本地精确过滤。
                    let mut versions = core
                        .bbsmc_client()
                        .list_project_versions(&clean, &[], &[], leader_cancel)
                        .await?;
                    let cached_detail = core
                        .meta_cache()
                        .peek_json::<Value>(
                            core.db_opt(),
                            &format!("bbsmc_project:{}", clean.to_ascii_lowercase()),
                            BBSMC_PROJECT_TTL,
                        )
                        .await;
                    let slug = cached_detail
                        .as_ref()
                        .and_then(|v| v.get("slug").and_then(Value::as_str))
                        .unwrap_or(&clean);
                    let project_type = cached_detail
                        .as_ref()
                        .and_then(|v| v.get("project_type").and_then(Value::as_str))
                        .unwrap_or("modpack");
                    for v in &mut versions {
                        tag_bbsmc_version(v, slug, project_type);
                    }
                    if !games_owned.is_empty() {
                        versions.retain(|v| {
                            v.game_versions.is_empty()
                                || v.game_versions
                                    .iter()
                                    .any(|gv| games_owned.iter().any(|want| want == gv))
                        });
                    }
                    if !loaders_owned.is_empty() {
                        let allowed: Vec<String> =
                            loaders_owned.iter().map(ToString::to_string).collect();
                        versions.retain(|v| {
                            v.loaders.is_empty()
                                || v.loaders
                                    .iter()
                                    .any(|l| allowed.iter().any(|a| a.eq_ignore_ascii_case(l)))
                        });
                    }
                    Ok(versions)
                },
            )
            .await
    }
}
