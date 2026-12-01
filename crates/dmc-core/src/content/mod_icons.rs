//! 缺失内嵌图标的模组远端图标补全与 SQLite `cache_kv` 持久化缓存。
//!
//! - `mod.list` 仅调用同步 0ms `hydrate_cached_remote_icons`（离线安全，守住 INV-01）；
//! - `mod.resolve_icons` 在后台分三步补全无图标模组：Modrinth SHA-512 精确反查 →
//!   Modrinth 批量项目标识/slug 反查 → 可选 CurseForge 指纹与词典 ID 反查（`mod_icons_cf.rs`）；
//! - 所有远端图标链接均强制校验为桌面 CSP 白名单 HTTPS 域名（`cdn.modrinth.com` / `*.forgecdn.net`）。

#[path = "mod_icons_cf.rs"]
mod cf;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::Arc;

use reqwest::Url;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

#[cfg(test)]
use cf::compute_curseforge_fingerprint;
use cf::resolve_via_curseforge;

use super::mods::InstalledModEntry;
use super::search::{modrinth::ModrinthProject, CurseForgeClient, ModrinthClient};
use crate::error::DmcResult;
use crate::net::client::redact_url_userinfo;
use crate::storage::AppDb;

const CACHE_KEY_PREFIX: &str = "mod_remote_icon_v2:";
const HIT_TTL_SECS: u64 = 30 * 24 * 3600;
const MISS_TTL_SECS: u64 = 6 * 3600;

/// 单个已安装模组补全后的远端图标与项目页链接。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ResolvedModIcon {
    /// 经 CSP 域名核验的远端图标地址。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_url: Option<String>,
    /// 若通过 Modrinth 匹配成功，附带对应项目页链接。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modrinth_url: Option<String>,
}

/// 批量补全实例缺失模组图标的结果。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ResolveModIconsResult {
    /// 按模组文件名映射的远端图标补全结果。
    pub resolved: BTreeMap<String, ResolvedModIcon>,
    /// 本次成功解析出图标的模组数量。
    pub resolved_count: usize,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct CachedRemoteIcon {
    icon_url: Option<String>,
    modrinth_url: Option<String>,
    #[serde(default)]
    checked_cf: bool,
}

/// 同步从 SQLite `cache_kv` 水合已缓存的远端图标与项目链接（0ms 零网络，离线安全）。
pub(crate) fn hydrate_cached_remote_icons(db: Option<&AppDb>, mods: &mut [InstalledModEntry]) {
    let Some(db) = db else {
        return;
    };
    let cached = read_cached_icons(
        db,
        mods.iter().filter(|entry| entry.icon_data_url.is_none()),
    );
    for entry in mods
        .iter_mut()
        .filter(|entry| entry.icon_data_url.is_none())
    {
        let Some(cached) = cached.get(&entry.sha512) else {
            continue;
        };
        if entry.icon_url.is_none() {
            entry.icon_url = cached
                .icon_url
                .as_deref()
                .and_then(sanitize_remote_icon_url);
        }
        if entry.modrinth_url.is_none() {
            entry.modrinth_url = cached
                .modrinth_url
                .as_ref()
                .filter(|u| u.starts_with("https://modrinth.com/mod/"))
                .cloned();
        }
    }
}

/// 在后台联网补全缺失图标的已安装模组，并将结果写入 SQLite `cache_kv`。
pub(crate) async fn resolve_missing_mod_icons(
    instance_root: PathBuf,
    mods: Vec<InstalledModEntry>,
    db: Option<Arc<AppDb>>,
    modrinth: ModrinthClient,
    curseforge: Option<CurseForgeClient>,
    cancel: CancellationToken,
) -> DmcResult<ResolveModIconsResult> {
    let has_cf = curseforge.is_some();
    let mut pending: Vec<_> = mods
        .into_iter()
        .filter(|m| m.icon_data_url.is_none() && m.icon_url.is_none() && !m.sha512.is_empty())
        .collect();
    if let Some(db) = db.as_deref() {
        let cached = read_cached_icons(db, pending.iter());
        pending.retain(|m| {
            cached
                .get(&m.sha512)
                .is_none_or(|c| c.icon_url.is_none() && has_cf && !c.checked_cf)
        });
    }
    if pending.is_empty() {
        return Ok(ResolveModIconsResult::default());
    }

    let mut found: BTreeMap<String, ResolvedModIcon> = BTreeMap::new();
    let mut modrinth_ok =
        resolve_via_modrinth_hashes(&pending, &modrinth, &cancel, &mut found).await;
    if resolve_via_modrinth_slugs(&pending, &modrinth, &cancel, &mut found).await {
        modrinth_ok = true;
    }

    let mut cf_ok = !has_cf;
    if let Some(cf) = curseforge.as_ref() {
        let missing: Vec<&InstalledModEntry> = pending
            .iter()
            .filter(|m| !found.contains_key(&m.sha512))
            .collect();
        cf_ok = if missing.is_empty() {
            true
        } else {
            resolve_via_curseforge(
                &instance_root,
                &missing,
                db.as_deref(),
                cf,
                &cancel,
                &mut found,
            )
            .await
        };
    }

    if let Some(db) = db.as_deref() {
        persist_icon_results(db, &pending, &found, has_cf && cf_ok, modrinth_ok && cf_ok);
    }

    let mut resolved = BTreeMap::new();
    for entry in pending {
        if let Some(hit) = found.get(&entry.sha512) {
            if hit.icon_url.is_some() {
                resolved.insert(entry.file_name, hit.clone());
            }
        }
    }
    let resolved_count = resolved.len();
    Ok(ResolveModIconsResult {
        resolved,
        resolved_count,
    })
}

fn modrinth_icon(project: &ModrinthProject) -> Option<ResolvedModIcon> {
    let url = sanitize_remote_icon_url(project.icon_url.as_deref()?)?;
    Some(ResolvedModIcon {
        icon_url: Some(url),
        modrinth_url: Some(format!("https://modrinth.com/mod/{}", project.slug)),
    })
}

async fn resolve_via_modrinth_hashes(
    pending: &[InstalledModEntry],
    modrinth: &ModrinthClient,
    cancel: &CancellationToken,
    found: &mut BTreeMap<String, ResolvedModIcon>,
) -> bool {
    let hashes: Vec<String> = pending
        .iter()
        .map(|m| &m.sha512)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .cloned()
        .collect();
    let Ok(versions) = modrinth
        .lookup_versions_by_hashes(&hashes, cancel.clone())
        .await
    else {
        return false;
    };
    let project_ids: Vec<String> = versions
        .values()
        .map(|v| &v.project_id)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .cloned()
        .collect();
    if project_ids.is_empty() {
        return true;
    }
    let Ok(projects) = modrinth.get_projects(&project_ids, cancel.clone()).await else {
        return false;
    };
    let by_id: BTreeMap<_, _> = projects.iter().map(|p| (&p.id, modrinth_icon(p))).collect();
    for (sha512, version) in versions {
        if let Some(Some(icon)) = by_id.get(&version.project_id) {
            found.insert(sha512, icon.clone());
        }
    }
    true
}

async fn resolve_via_modrinth_slugs(
    pending: &[InstalledModEntry],
    modrinth: &ModrinthClient,
    cancel: &CancellationToken,
    found: &mut BTreeMap<String, ResolvedModIcon>,
) -> bool {
    let mut slug_to_shas: BTreeMap<String, Vec<&str>> = BTreeMap::new();
    for entry in pending {
        if found.contains_key(&entry.sha512) {
            continue;
        }
        for slug in candidate_modrinth_slugs(entry) {
            slug_to_shas
                .entry(slug)
                .or_default()
                .push(entry.sha512.as_str());
        }
    }
    if slug_to_shas.is_empty() {
        return true;
    }
    let slugs: Vec<String> = slug_to_shas.keys().cloned().collect();
    let Ok(projects) = modrinth.get_projects(&slugs, cancel.clone()).await else {
        return false;
    };
    for project in projects {
        if project.project_type != "mod" {
            continue;
        }
        let Some(icon) = modrinth_icon(&project) else {
            continue;
        };
        if let Some(shas) = slug_to_shas.remove(&project.slug.to_ascii_lowercase()) {
            for sha in shas {
                found.entry(sha.to_owned()).or_insert_with(|| icon.clone());
            }
        }
    }
    true
}

pub(super) fn candidate_modrinth_slugs(entry: &InstalledModEntry) -> Vec<String> {
    let mut out = Vec::new();
    let mut push = |raw: &str| {
        let slug = raw.trim().to_ascii_lowercase();
        if slug.len() >= 2
            && slug
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
            && !out.contains(&slug)
        {
            out.push(slug);
        }
    };
    if let Some(url) = entry.modrinth_url.as_deref() {
        if let Some(slug) = url.strip_prefix("https://modrinth.com/mod/") {
            push(slug.trim_end_matches('/'));
        }
    }
    if let Some(id) = entry.mod_id.as_deref() {
        push(id);
        if id.contains('_') {
            push(&id.replace('_', "-"));
        }
    }
    if let Some(name) = entry.display_name.as_deref() {
        let base = name
            .split(" (")
            .last()
            .unwrap_or(name)
            .trim_end_matches(')');
        if let Some(slug) = slugify_display_name(base) {
            push(&slug);
        }
    }
    out
}

fn slugify_display_name(raw: &str) -> Option<String> {
    let mut slug = String::new();
    let mut last_dash = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if matches!(ch, '\'' | '’') {
            continue;
        } else if !slug.is_empty() && !last_dash {
            slug.push('-');
            last_dash = true;
        }
    }
    slug.truncate(slug.trim_end_matches('-').len());
    (slug.len() >= 3).then_some(slug)
}

fn persist_icon_results(
    db: &AppDb,
    pending: &[InstalledModEntry],
    found: &BTreeMap<String, ResolvedModIcon>,
    checked_cf: bool,
    cache_misses: bool,
) {
    for entry in pending {
        let (icon, ttl) = match found.get(&entry.sha512) {
            Some(hit) if hit.icon_url.is_some() => (hit.clone(), HIT_TTL_SECS),
            _ if cache_misses => (ResolvedModIcon::default(), MISS_TTL_SECS),
            _ => continue,
        };
        let payload = CachedRemoteIcon {
            icon_url: icon.icon_url,
            modrinth_url: icon.modrinth_url,
            checked_cf,
        };
        if let Ok(json) = serde_json::to_string(&payload) {
            let _ = db.set_with_ttl(
                &format!("{CACHE_KEY_PREFIX}{}", entry.sha512),
                &json,
                Some(ttl),
            );
        }
    }
}

fn read_cached_icons<'a>(
    db: &AppDb,
    entries: impl Iterator<Item = &'a InstalledModEntry>,
) -> HashMap<String, CachedRemoteIcon> {
    let hashes: Vec<_> = entries
        .map(|entry| entry.sha512.as_str())
        .filter(|sha| !sha.is_empty())
        .collect();
    db.cache_values_by_id(CACHE_KEY_PREFIX, &hashes)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(key, json)| Some((key, serde_json::from_str(&json).ok()?)))
        .collect()
}

/// 核验远端图标地址是否属于桌面端 CSP 白名单 CDN，且不含凭据或查询参数。
pub(crate) fn sanitize_remote_icon_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let end = trimmed.find(['?', '#']).unwrap_or(trimmed.len());
    let cleaned = redact_url_userinfo(&trimmed[..end]);
    let url = Url::parse(&cleaned).ok()?;
    let host = url.host_str()?;
    let allowed = host.eq_ignore_ascii_case("cdn.modrinth.com")
        || host.eq_ignore_ascii_case("media.forgecdn.net")
        || host.eq_ignore_ascii_case("mediafilez.forgecdn.net")
        || host.eq_ignore_ascii_case("edge.forgecdn.net");
    if url.scheme() == "https"
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && allowed
    {
        Some(cleaned)
    } else {
        None
    }
}

#[cfg(test)]
#[path = "mod_icons_tests.rs"]
mod tests;
