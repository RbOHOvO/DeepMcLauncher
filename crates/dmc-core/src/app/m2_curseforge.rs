//! 应用层 CurseForge API Key 加密管理、脱敏注册与二级缓存查询入口。
//!
//! 严格遵守 INV-04：密钥仅从 `<AppDir>/credentials.enc`（键 `content:curseforge_api_key`）
//! 或环境变量 `DMC_CURSEFORGE_API_KEY` 读取，加载及保存瞬间即以 `"api_key"` 类别登记至 `Redactor`，
//! 对外仅暴露 `{ has_api_key: bool }` 状态，绝不返回或记录明文。

use std::time::Duration;

use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use super::meta_cache::MetaCache;
use super::AppCore;
use crate::content::search::{
    format_bilingual_title, mcmod_url, parse_curseforge_id, CurseForgeClient, ModrinthVersion,
    CURSEFORGE_API_KEY_ENV, CURSEFORGE_API_KEY_VAULT_ID,
};
use crate::error::{DmcError, DmcResult};
use crate::types::{LoaderKind, RedactedSecret};

const CURSEFORGE_PROJECT_TTL: Duration = Duration::from_secs(600);
const CURSEFORGE_VERSIONS_TTL: Duration = Duration::from_secs(300);

impl AppCore {
    /// 读取 CurseForge API Key：优先加密凭据箱，其次回退 `DMC_CURSEFORGE_API_KEY`，
    /// 返回前强制向全局 `Redactor` 以 `"api_key"` 标签登记脱敏词条。
    pub fn curseforge_api_key(&self) -> DmcResult<Option<RedactedSecret>> {
        if let Ok(vault) = self.vault() {
            if let Some(secret) = vault.get(CURSEFORGE_API_KEY_VAULT_ID)? {
                let trimmed = secret.expose_secret().trim();
                if !trimmed.is_empty() {
                    self.redactor.try_register("api_key", trimmed)?;
                    return Ok(Some(RedactedSecret::new(trimmed.to_owned())));
                }
            }
        }
        if let Ok(raw) = std::env::var(CURSEFORGE_API_KEY_ENV) {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                self.redactor.try_register("api_key", trimmed)?;
                return Ok(Some(RedactedSecret::new(trimmed.to_owned())));
            }
        }
        Ok(None)
    }

    /// 返回当前是否存在可用 CurseForge API Key（凭据箱或环境变量），绝不暴露明文。
    pub fn has_curseforge_api_key(&self) -> DmcResult<bool> {
        Ok(self.curseforge_api_key()?.is_some())
    }

    /// 加密保存或清除 CurseForge API Key，并失效相关市场缓存；返回最新 `has_api_key` 布尔态。
    pub fn set_curseforge_api_key(&self, raw_key: Option<&str>) -> DmcResult<bool> {
        let vault = self.vault()?;
        match raw_key.map(str::trim).filter(|s| !s.is_empty()) {
            Some(trimmed) => {
                // 进入核心瞬间登记至全局脱敏器，确保后续校验错误或日志均不会回显明文。
                self.redactor.try_register("api_key", trimmed)?;
                if trimmed.bytes().any(|b| b < 0x20 || b == 0x7f) {
                    return Err(DmcError::invalid_params(
                        "CurseForge API Key 不能包含换行或控制字符。",
                    ));
                }
                vault.set(
                    CURSEFORGE_API_KEY_VAULT_ID,
                    RedactedSecret::new(trimmed.to_owned()),
                )?;
            }
            None => {
                vault.remove(CURSEFORGE_API_KEY_VAULT_ID)?;
            }
        }
        self.invalidate_curseforge_caches();
        self.has_curseforge_api_key()
    }

    /// 用当前全局网络配置构造 CurseForge 客户端：优先用户加密密钥，否则在启用国内镜像源时自动回退零密钥 MCIM 镜像。
    pub fn curseforge_client(&self) -> DmcResult<Option<CurseForgeClient>> {
        if let Some(key) = self.curseforge_api_key()? {
            return Ok(Some(CurseForgeClient::new(
                self.net_client.current_http(),
                key,
            )));
        }
        if self.mirrors().is_mirror_enabled("bmclapi") {
            return Ok(Some(CurseForgeClient::new_mcim_mirror(
                self.net_client.current_http(),
            )));
        }
        Ok(None)
    }

    /// 获取必须可用的 CurseForge 客户端，密钥与国内镜像均未开启时返回指向设置的清晰指引。
    pub fn require_curseforge_client(&self) -> DmcResult<CurseForgeClient> {
        self.curseforge_client()?.ok_or_else(|| {
            DmcError::auth_failed("尚未配置 CurseForge API Key，且国内镜像源已关闭。")
                .with_hint("请前往「设置 → 下载网络」开启镜像加速，或加密配置 CurseForge API Key。")
        })
    }

    /// 清除受 CurseForge 密钥切换影响的市场查询与详情缓存。
    pub(crate) fn invalidate_curseforge_caches(&self) {
        let db = self.db_opt();
        self.meta_cache().invalidate_prefix(db, "modrinth_search:");
        self.meta_cache().invalidate_prefix(db, "content_search:");
        self.meta_cache().invalidate_prefix(db, "cf_project:");
        self.meta_cache().invalidate_prefix(db, "cf_versions:");
        self.meta_cache().invalidate_prefix(db, "cf_file:");
        self.meta_cache().invalidate_prefix(db, "cf_slug:");
    }

    /// 将 CurseForge 数字 ID（含 `cf:` 前缀）或项目 slug 解析为数字项目 ID（优先 0ms 本地词典，再查二级缓存与远端 slug 接口）。
    pub async fn resolve_curseforge_mod_id_cached(
        &self,
        id_or_slug: &str,
        cancel: CancellationToken,
    ) -> DmcResult<u64> {
        let trimmed = id_or_slug.trim();
        if let Some(id) = parse_curseforge_id(trimmed) {
            return Ok(id);
        }
        if trimmed.starts_with("cf:") || trimmed.starts_with("CF:") {
            return Err(DmcError::invalid_params(
                "CurseForge 项目标识必须是有效的数字 ID。",
            ));
        }
        let slug = trimmed.to_ascii_lowercase();
        if slug.is_empty()
            || slug.len() > 128
            || !slug
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return Err(DmcError::invalid_params(
                "CurseForge 项目标识必须是有效的数字 ID 或 slug。",
            )
            .with_hint(
                "请先调用 content.search 查询准确的 CurseForge 数字项目 ID（cf:<数字ID>）。",
            ));
        }
        let _ = self.ensure_zh_seeded_fast().await;
        if let Some(db) = self.db_opt().cloned() {
            let slug_copy = slug.clone();
            if let Ok(Some(id)) = tokio::task::spawn_blocking(move || {
                let row = db
                    .lookup_zh_mod_by_slug(&slug_copy)
                    .ok()
                    .flatten()
                    .or_else(|| {
                        slug_copy
                            .contains('_')
                            .then(|| slug_copy.replace('_', "-"))
                            .and_then(|alt| db.lookup_zh_mod_by_slug(&alt).ok().flatten())
                    });
                row.and_then(|r| r.curseforge_id)
                    .and_then(|id| u64::try_from(id).ok())
                    .filter(|&id| id > 0)
            })
            .await
            {
                return Ok(id);
            }
        }
        let key = format!("cf_slug:{slug}");
        let core = self.clone();
        let slug_req = slug.clone();
        let resolved: Option<u64> = self
            .meta_cache()
            .get_or_fetch_json(
                self.db_opt(),
                &key,
                CURSEFORGE_PROJECT_TTL,
                false,
                &cancel,
                |id: &Option<u64>| id.is_some(),
                move |leader_cancel| async move {
                    let client = core.require_curseforge_client()?;
                    client
                        .resolve_mod_id_by_slug(&slug_req, leader_cancel)
                        .await
                },
            )
            .await?;
        resolved.ok_or_else(|| {
            DmcError::not_found(format!("未找到 CurseForge 项目：{slug}")).with_hint(
                "请先调用 content.search 查询准确的 CurseForge 数字项目 ID（cf:<数字ID>）。",
            )
        })
    }

    /// 带二级缓存的 CurseForge 项目详情查询（自动关联本地中文词典 `curseforge_id` 与 MC 百科链接）。
    pub async fn get_curseforge_project_cached(
        &self,
        mod_id: u64,
        cancel: CancellationToken,
    ) -> DmcResult<Value> {
        let key = format!("cf_project:{mod_id}");
        let core = self.clone();
        self.meta_cache()
            .get_or_fetch_json(
                self.db_opt(),
                &key,
                CURSEFORGE_PROJECT_TTL,
                false,
                &cancel,
                |_| true,
                move |leader_cancel| async move {
                    let client = core.require_curseforge_client()?;
                    let project = client.get_mod(mod_id, leader_cancel).await?;
                    let _ = core.ensure_zh_seeded_fast().await;
                    let db = core.db_opt().cloned();
                    let slug = project.slug.clone();
                    let cf_i64 = i64::try_from(project.id).ok();
                    let zh_row = tokio::task::spawn_blocking(move || {
                        let db = db?;
                        cf_i64
                            .and_then(|id| db.lookup_zh_mod_by_curseforge_id(id).ok().flatten())
                            .or_else(|| db.lookup_zh_mod_by_slug(&slug).ok().flatten())
                    })
                    .await
                    .unwrap_or_default();
                    let zh_name = zh_row.as_ref().map(|r| r.zh_name.clone());
                    let display_title = format_bilingual_title(zh_name.as_deref(), &project.title);
                    let mcmod = zh_row.as_ref().and_then(|r| r.mcmod_id.map(mcmod_url));
                    Ok(json!({
                        "id": format!("cf:{}", project.id),
                        "curseforge_id": project.id,
                        "source": "curseforge",
                        "slug": project.slug,
                        "title": project.title,
                        "display_title": display_title,
                        "zh_name": zh_name,
                        "project_type": project.project_type,
                        "description": project.description,
                        "mcmod_url": mcmod,
                        "website_url": project.website_url,
                        "icon_url": project.icon_url,
                        "allow_distribution": project.allow_distribution,
                    }))
                },
            )
            .await
    }

    fn cf_versions_cache_key(
        mod_id: u64,
        loaders: &[LoaderKind],
        game_versions: &[String],
    ) -> DmcResult<String> {
        let canonical = serde_json::to_string(&(mod_id, loaders, game_versions))?;
        Ok(MetaCache::hash_key("cf_versions:", &canonical))
    }

    /// 仅从缓存窥探已存在的 CurseForge 项目发布文件列表（0ms）。
    pub(crate) async fn peek_cached_curseforge_versions(
        &self,
        mod_id: u64,
        loaders: &[LoaderKind],
        game_versions: &[String],
    ) -> Option<Vec<ModrinthVersion>> {
        let key = Self::cf_versions_cache_key(mod_id, loaders, game_versions).ok()?;
        self.meta_cache()
            .peek_json(self.db_opt(), &key, CURSEFORGE_VERSIONS_TTL)
            .await
    }

    /// 带二级缓存与单飞合并的 CurseForge 项目发布文件列表查询。
    pub async fn list_curseforge_versions_cached(
        &self,
        mod_id: u64,
        loaders: &[LoaderKind],
        game_versions: &[String],
        cancel: CancellationToken,
    ) -> DmcResult<Vec<ModrinthVersion>> {
        let key = Self::cf_versions_cache_key(mod_id, loaders, game_versions)?;
        let core = self.clone();
        let loaders_owned = loaders.to_vec();
        let games_owned = game_versions.to_vec();
        self.meta_cache()
            .get_or_fetch_json(
                self.db_opt(),
                &key,
                CURSEFORGE_VERSIONS_TTL,
                false,
                &cancel,
                |_| true,
                move |leader_cancel| async move {
                    let client = core.require_curseforge_client()?;
                    let website_url = core
                        .meta_cache()
                        .peek_json::<Value>(
                            core.db_opt(),
                            &format!("cf_project:{mod_id}"),
                            CURSEFORGE_PROJECT_TTL,
                        )
                        .await
                        .and_then(|v| {
                            v.get("website_url")
                                .and_then(Value::as_str)
                                .map(str::to_owned)
                        });
                    client
                        .list_mod_files(
                            mod_id,
                            &loaders_owned,
                            &games_owned,
                            website_url.as_deref(),
                            leader_cancel,
                        )
                        .await
                },
            )
            .await
    }

    /// 带二级缓存的单个 CurseForge 文件精准查询（用于超 50 文件项目的 `version_id` 兜底解析，强校验 `mod_id` 归属）。
    pub async fn get_curseforge_file_version_cached(
        &self,
        mod_id: u64,
        file_id: u64,
        cancel: CancellationToken,
    ) -> DmcResult<Option<ModrinthVersion>> {
        let key = format!("cf_file:{mod_id}:{file_id}");
        let core = self.clone();
        self.meta_cache()
            .get_or_fetch_json(
                self.db_opt(),
                &key,
                CURSEFORGE_VERSIONS_TTL,
                false,
                &cancel,
                |opt: &Option<ModrinthVersion>| opt.is_some(),
                move |leader_cancel| async move {
                    let client = core.require_curseforge_client()?;
                    let website_url = core
                        .meta_cache()
                        .peek_json::<Value>(
                            core.db_opt(),
                            &format!("cf_project:{mod_id}"),
                            CURSEFORGE_PROJECT_TTL,
                        )
                        .await
                        .and_then(|v| {
                            v.get("website_url")
                                .and_then(Value::as_str)
                                .map(str::to_owned)
                        });
                    client
                        .get_mod_file(mod_id, file_id, website_url.as_deref(), leader_cancel)
                        .await
                },
            )
            .await
    }
}
