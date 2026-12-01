//! CurseForge 模组图标补全：流式 MurmurHash2 指纹计算与词典 ID 批量反查。

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use tokio_util::sync::CancellationToken;

use super::{candidate_modrinth_slugs, sanitize_remote_icon_url, ResolvedModIcon};
use crate::content::checked_path;
use crate::content::mods::InstalledModEntry;
use crate::content::search::CurseForgeClient;
use crate::storage::AppDb;

const CF_MURMUR_SEED: u32 = 1;
const CF_MURMUR_MUL: u32 = 0x5bd1_e995;

/// 通过 CurseForge 文件指纹与 `zh_mod_index.curseforge_id` 批量补全缺失模组图标。
pub(super) async fn resolve_via_curseforge(
    instance_root: &Path,
    missing: &[&InstalledModEntry],
    db: Option<&AppDb>,
    cf: &CurseForgeClient,
    cancel: &CancellationToken,
    found: &mut BTreeMap<String, ResolvedModIcon>,
) -> bool {
    let pairs: Vec<(String, String)> = missing
        .iter()
        .map(|m| (m.sha512.clone(), m.rel_path.clone()))
        .collect();
    let root = instance_root.to_path_buf();
    let hashed = tokio::task::spawn_blocking(move || {
        let mut fp_to_shas: BTreeMap<u32, Vec<String>> = BTreeMap::new();
        for (sha, rel) in pairs {
            if let Ok(path) = checked_path(&root, &rel) {
                if let Some(fp) = compute_curseforge_fingerprint(&path) {
                    fp_to_shas.entry(fp).or_default().push(sha);
                }
            }
        }
        fp_to_shas
    })
    .await
    .unwrap_or_default();

    let mut sha_to_cf_id: BTreeMap<String, u64> = BTreeMap::new();
    let mut ok = true;
    if !hashed.is_empty() {
        let fps: Vec<u32> = hashed.keys().copied().collect();
        match cf.match_fingerprints(&fps, cancel.clone()).await {
            Ok(matches) => {
                for (fp, mod_id) in matches {
                    if let Some(shas) = hashed.get(&fp) {
                        for sha in shas {
                            sha_to_cf_id.insert(sha.clone(), mod_id);
                        }
                    }
                }
            }
            Err(_) => ok = false,
        }
    }

    if let Some(db) = db {
        let slugs: Vec<String> = missing
            .iter()
            .filter(|m| !sha_to_cf_id.contains_key(&m.sha512))
            .flat_map(|m| candidate_modrinth_slugs(m))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let refs: Vec<&str> = slugs.iter().map(String::as_str).collect();
        if let Ok(records) = db.lookup_zh_mods_by_slug(&refs) {
            for entry in missing {
                if sha_to_cf_id.contains_key(&entry.sha512) {
                    continue;
                }
                for slug in candidate_modrinth_slugs(entry) {
                    if let Some(cf_id) = records
                        .get(&slug)
                        .and_then(|r| r.curseforge_id)
                        .and_then(|id| u64::try_from(id).ok())
                    {
                        sha_to_cf_id.insert(entry.sha512.clone(), cf_id);
                        break;
                    }
                }
            }
        }
    }

    let cf_ids: Vec<u64> = sha_to_cf_id
        .values()
        .copied()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    if cf_ids.is_empty() {
        return ok;
    }
    let Ok(hits) = cf.get_mods_by_ids(&cf_ids, cancel.clone()).await else {
        return false;
    };
    let icons_by_id: BTreeMap<u64, String> = hits
        .into_iter()
        .filter_map(|hit| {
            let id = hit.curseforge_id?;
            let url = hit.icon_url.as_deref().and_then(sanitize_remote_icon_url)?;
            Some((id, url))
        })
        .collect();
    for (sha, cf_id) in sha_to_cf_id {
        if let Some(icon_url) = icons_by_id.get(&cf_id) {
            found.entry(sha).or_insert_with(|| ResolvedModIcon {
                icon_url: Some(icon_url.clone()),
                modrinth_url: None,
            });
        }
    }
    ok
}

/// 流式计算 CurseForge 规范的 MurmurHash2（32 位，种子 1，跳过 `0x09/0x0A/0x0D/0x20` 空白字节）。
pub(super) fn compute_curseforge_fingerprint(path: &Path) -> Option<u32> {
    let mut file = File::open(path).ok()?;
    let mut buf = [0u8; 64 * 1024];
    let mut filtered_len = 0u32;
    loop {
        let n = file.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        for &b in &buf[..n] {
            if !is_cf_whitespace(b) {
                filtered_len = filtered_len.wrapping_add(1);
            }
        }
    }
    file.seek(SeekFrom::Start(0)).ok()?;
    let mut h = CF_MURMUR_SEED ^ filtered_len;
    let mut rem = [0u8; 4];
    let mut rem_len = 0usize;
    loop {
        let n = file.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        for &b in &buf[..n] {
            if is_cf_whitespace(b) {
                continue;
            }
            rem[rem_len] = b;
            rem_len += 1;
            if rem_len == 4 {
                let mut k = u32::from_le_bytes(rem);
                k = k.wrapping_mul(CF_MURMUR_MUL);
                k ^= k >> 24;
                k = k.wrapping_mul(CF_MURMUR_MUL);
                h = h.wrapping_mul(CF_MURMUR_MUL);
                h ^= k;
                rem_len = 0;
            }
        }
    }
    if rem_len >= 3 {
        h ^= u32::from(rem[2]) << 16;
    }
    if rem_len >= 2 {
        h ^= u32::from(rem[1]) << 8;
    }
    if rem_len >= 1 {
        h ^= u32::from(rem[0]);
        h = h.wrapping_mul(CF_MURMUR_MUL);
    }
    h ^= h >> 13;
    h = h.wrapping_mul(CF_MURMUR_MUL);
    h ^= h >> 15;
    Some(h)
}

#[inline]
fn is_cf_whitespace(b: u8) -> bool {
    matches!(b, 9 | 10 | 13 | 32)
}
