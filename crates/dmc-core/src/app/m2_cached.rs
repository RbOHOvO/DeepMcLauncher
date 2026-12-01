//! Modrinth 市场接口二级缓存、中文词典预热速路径与本地 `mods/` 目录指纹计算。
//!
//! 仅缓存 Modrinth 公开项目详情、发布版本列表与在线搜索页（断网降级结果绝不入缓存），
//! 同时为本地 3 层套娃体检提供毫秒级目录元信息指纹以消除重复 ZIP 扫描。

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, RwLock};
use std::time::{Duration, Instant, UNIX_EPOCH};

use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use super::m2_content::m2_blocking;
use super::meta_cache::MetaCache;
use super::AppCore;
use crate::content::mods::InstalledModEntry;
use crate::content::search::{
    format_bilingual_title, mcmod_url, search_content_aggregated_with_bbsmc, seed_builtin_zh_index,
    ContentSearchOutcome, ContentSearchRequest, ModrinthVersion,
};
use crate::error::DmcResult;
use crate::types::LoaderKind;

const MODRINTH_SEARCH_TTL: Duration = Duration::from_secs(300);
const MODRINTH_PROJECT_TTL: Duration = Duration::from_secs(600);
const MODRINTH_VERSIONS_TTL: Duration = Duration::from_secs(300);

impl AppCore {
    /// 在一次阻塞任务中校验目录与配置，并保留图标解析所需的同一目录。
    pub(super) async fn list_instance_mods_with_root(
        &self,
        instance_id: &str,
    ) -> DmcResult<(PathBuf, Vec<InstalledModEntry>)> {
        let (core, id) = (self.clone(), instance_id.to_owned());
        m2_blocking(move || {
            let _ = core.ensure_zh_mod_index_seeded();
            let root = core.m2_root(&id)?;
            let (_, fingerprint) = core.load_instance_with_fingerprint(&id)?;
            let mods = core.list_mods_at(&root, &fingerprint)?;
            Ok((root, mods))
        })
        .await
    }

    pub(super) fn list_mods_at(
        &self,
        root: &Path,
        fingerprint: &str,
    ) -> DmcResult<Vec<InstalledModEntry>> {
        let mut mods = list_installed_mods_cached(root, fingerprint)?;
        let db = self.db_opt().map(Arc::as_ref);
        enrich_installed_mods_zh(db, &mut mods);
        crate::content::mod_icons::hydrate_cached_remote_icons(db, &mut mods);
        Ok(mods)
    }

    /// 快速确保中文词典已灌入（每进程仅在首次未置位时查库，后续 0ms 直接返回）。
    pub(crate) async fn ensure_zh_seeded_fast(&self) -> DmcResult<()> {
        if self.meta_cache().is_zh_seeded() {
            return Ok(());
        }
        let db = Arc::clone(self.db()?);
        let cache = self.meta_cache().clone();
        m2_blocking(move || {
            seed_builtin_zh_index(&db)?;
            cache.mark_zh_seeded();
            Ok(())
        })
        .await
    }

    /// 带热内存 + SQLite 二级缓存及在途单飞合并的 Modrinth + CurseForge(含 MCIM) + BBSMC 聚合市场搜索（断网结果永不入缓存）。
    pub(crate) async fn search_content_cached(
        &self,
        req: &ContentSearchRequest,
        cancel: CancellationToken,
    ) -> DmcResult<ContentSearchOutcome> {
        let cf_mode = if self.has_curseforge_api_key().unwrap_or(false) {
            "official"
        } else if self.mirrors().is_mirror_enabled("bmclapi") {
            "mcim"
        } else {
            "none"
        };
        let canonical = serde_json::to_string(&(req, cf_mode))?;
        let key = MetaCache::hash_key("content_search:v3:", &canonical);
        let core = self.clone();
        let req_owned = req.clone();
        self.meta_cache()
            .get_or_fetch_json(
                self.db_opt(),
                &key,
                MODRINTH_SEARCH_TTL,
                false,
                &cancel,
                |outcome: &ContentSearchOutcome| {
                    !outcome.offline && outcome.curseforge_notice.is_none()
                },
                move |leader_cancel| async move {
                    core.ensure_zh_seeded_fast().await?;
                    let cf_client = core.curseforge_client()?;
                    let bbsmc = core.bbsmc_client();
                    search_content_aggregated_with_bbsmc(
                        core.db()?,
                        &core.modrinth_client(),
                        cf_client.as_ref(),
                        Some(&bbsmc),
                        &req_owned,
                        leader_cancel,
                    )
                    .await
                },
            )
            .await
    }

    /// 带二级缓存与 ID/Slug 双键回填的 Modrinth 项目详情查询（同时附带中译与 MC 百科链接）。
    pub async fn get_modrinth_project_cached(
        &self,
        id_or_slug: &str,
        cancel: CancellationToken,
    ) -> DmcResult<Value> {
        let normalized = id_or_slug.trim().to_ascii_lowercase();
        let key = format!("modrinth_project:{normalized}");
        let core = self.clone();
        let lookup = id_or_slug.trim().to_owned();
        let result: Value = self
            .meta_cache()
            .get_or_fetch_json(
                self.db_opt(),
                &key,
                MODRINTH_PROJECT_TTL,
                false,
                &cancel,
                |_| true,
                move |leader_cancel| async move {
                    let project = core
                        .modrinth_client()
                        .get_project(&lookup, leader_cancel)
                        .await?;
                    let _ = core.ensure_zh_seeded_fast().await;
                    let db = core.db_opt().cloned();
                    let slug = project.slug.clone();
                    let zh_row = tokio::task::spawn_blocking(move || {
                        db?.lookup_zh_mod_by_slug(&slug).ok().flatten()
                    })
                    .await
                    .unwrap_or_default();
                    let zh_name = zh_row.as_ref().map(|r| r.zh_name.as_str());
                    let display_title = format_bilingual_title(zh_name, &project.title);
                    let mcmod = zh_row.as_ref().and_then(|r| r.mcmod_id.map(mcmod_url));
                    Ok(json!({
                        "id": project.id,
                        "slug": project.slug,
                        "title": project.title,
                        "display_title": display_title,
                        "zh_name": zh_name,
                        "project_type": project.project_type,
                        "description": project.description,
                        "mcmod_url": mcmod,
                    }))
                },
            )
            .await?;

        // 同步按 id 与 slug 双键写回，避免后续按另一键查询时重复拉取。
        for alias_field in ["id", "slug"] {
            if let Some(alias) = result
                .get(alias_field)
                .and_then(Value::as_str)
                .map(|s| s.to_ascii_lowercase())
            {
                let alias_key = format!("modrinth_project:{alias}");
                if alias_key != key {
                    self.meta_cache().put_json(
                        self.db_opt(),
                        &alias_key,
                        &result,
                        MODRINTH_PROJECT_TTL,
                    );
                }
            }
        }
        Ok(result)
    }

    /// 构造 Modrinth 项目版本列表的稳定缓存键。
    fn versions_cache_key(
        id_or_slug: &str,
        loaders: &[LoaderKind],
        game_versions: &[String],
    ) -> DmcResult<String> {
        let canonical = serde_json::to_string(&(
            id_or_slug.trim().to_ascii_lowercase(),
            loaders,
            game_versions,
        ))?;
        Ok(MetaCache::hash_key("modrinth_versions:", &canonical))
    }

    /// 仅从缓存窥探已存在的项目版本列表（0ms，不发网络请求；供安装解析复用详情页数据）。
    pub(crate) async fn peek_cached_modrinth_versions(
        &self,
        id_or_slug: &str,
        loaders: &[LoaderKind],
        game_versions: &[String],
    ) -> Option<Vec<ModrinthVersion>> {
        let key = Self::versions_cache_key(id_or_slug, loaders, game_versions).ok()?;
        self.meta_cache()
            .peek_json(self.db_opt(), &key, MODRINTH_VERSIONS_TTL)
            .await
    }

    /// 带二级缓存与单飞合并的 Modrinth 项目可用版本查询。
    pub async fn list_modrinth_versions_cached(
        &self,
        id_or_slug: &str,
        loaders: &[LoaderKind],
        game_versions: &[String],
        cancel: CancellationToken,
    ) -> DmcResult<Vec<ModrinthVersion>> {
        let key = Self::versions_cache_key(id_or_slug, loaders, game_versions)?;
        let core = self.clone();
        let lookup = id_or_slug.trim().to_owned();
        let loaders_owned = loaders.to_vec();
        let games_owned = game_versions.to_vec();
        self.meta_cache()
            .get_or_fetch_json(
                self.db_opt(),
                &key,
                MODRINTH_VERSIONS_TTL,
                false,
                &cancel,
                |_| true,
                move |leader_cancel| async move {
                    core.modrinth_client()
                        .list_project_versions(&lookup, &loaders_owned, &games_owned, leader_cancel)
                        .await
                },
            )
            .await
    }
}

const MAX_MOD_LIST_CACHE: usize = 16;

type ModListCacheMap = HashMap<PathBuf, (Instant, String, Vec<InstalledModEntry>)>;

fn mod_list_cache() -> &'static RwLock<ModListCacheMap> {
    static CACHE: OnceLock<RwLock<ModListCacheMap>> = OnceLock::new();
    CACHE.get_or_init(|| RwLock::new(HashMap::new()))
}

/// 按实例根目录与 `instance.toml` + `mods/` 复合指纹读取或填充原始模组扫描结果（未改动时 0ms 免重算哈希）。
fn list_installed_mods_cached(root: &Path, toml_fp: &str) -> DmcResult<Vec<InstalledModEntry>> {
    let mods_dir = root.join("mods");
    let fp = compute_mods_fingerprint(toml_fp, &mods_dir);
    if let Ok(guard) = mod_list_cache().read() {
        if let Some((_, cached_fp, entries)) = guard.get(root) {
            if cached_fp == &fp {
                return Ok(entries.clone());
            }
        }
    }
    let entries = crate::content::mods::list_installed_mods(root)?;
    if let Ok(mut guard) = mod_list_cache().write() {
        if guard.len() >= MAX_MOD_LIST_CACHE && !guard.contains_key(root) {
            if let Some(evict) = guard
                .iter()
                .min_by_key(|(_, (ts, _, _))| *ts)
                .map(|(k, _)| k.clone())
            {
                guard.remove(&evict);
            }
        }
        guard.insert(root.to_path_buf(), (Instant::now(), fp, entries.clone()));
    }
    Ok(entries)
}

/// 计算 `instance.toml` 指纹与 `mods/` 目录条目元信息（文件名/字节大小/纳秒修改时间）的复合指纹。
pub(super) fn compute_mods_fingerprint(toml_sha256: &str, mods_dir: &Path) -> String {
    let mut entries: Vec<(String, u64, u128)> = Vec::new();
    if let Ok(read_dir) = fs::read_dir(mods_dir) {
        for entry in read_dir.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let meta = match entry.metadata() {
                Ok(m) => m,
                Err(_) => continue,
            };
            let mtime_ns = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            entries.push((name, meta.len(), mtime_ns));
        }
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    let mut hasher = Sha256::new();
    hasher.update(toml_sha256.as_bytes());
    for (name, len, mtime) in entries {
        hasher.update(b"\0");
        hasher.update(name.as_bytes());
        hasher.update(b":");
        hasher.update(len.to_le_bytes());
        hasher.update(mtime.to_le_bytes());
    }
    hex::encode(hasher.finalize())
}

/// 按本地中文词典为已安装模组补全双语展示名（同时匹配原 `mod_id` 及连字符归一化 slug）。
fn enrich_installed_mods_zh(db: Option<&crate::storage::AppDb>, mods: &mut [InstalledModEntry]) {
    let Some(db) = db else {
        return;
    };
    let mut seen = HashSet::with_capacity(mods.len() * 2);
    for m in mods.iter() {
        if let Some(id) = m.mod_id.as_deref() {
            let lower = id.to_ascii_lowercase();
            if lower.contains('_') {
                seen.insert(lower.replace('_', "-"));
            }
            seen.insert(lower);
        }
    }
    if seen.is_empty() {
        return;
    }
    let refs: Vec<&str> = seen.iter().map(String::as_str).collect();
    let Ok(records) = db.lookup_zh_mods_by_slug(&refs) else {
        return;
    };
    for entry in mods {
        let Some(id) = entry.mod_id.as_deref() else {
            continue;
        };
        let lower = id.to_ascii_lowercase();
        let row = records.get(&lower).or_else(|| {
            if lower.contains('_') {
                records.get(&lower.replace('_', "-"))
            } else {
                None
            }
        });
        if let Some(row) = row {
            let base = entry.display_name.as_deref().unwrap_or(&row.en_name);
            entry.display_name = Some(format_bilingual_title(Some(&row.zh_name), base));
            entry.mcmod_url = row.mcmod_id.map(mcmod_url);
            entry.modrinth_url = row
                .modrinth_slug
                .as_deref()
                .map(|slug| format!("https://modrinth.com/mod/{slug}"));
        }
    }
}
