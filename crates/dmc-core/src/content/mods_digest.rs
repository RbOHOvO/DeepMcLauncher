//! 一次流式读取计算模组的 SHA-256 及额外指纹，并支持带前后指纹复核的条目构建。

use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::Arc;

use sha1::Sha1;
use sha2::{Digest, Sha256, Sha512};

use super::super::is_link;
use super::super::mod_meta::{extract_mod_display_meta, ModDisplayMeta};
use super::cache::{metadata_modified_unix, CachedModFile, ModCacheKey, ModFileCache};
use super::InstalledModEntry;
use crate::DmcResult;

/// 返回 SHA-256 和总字节数，同步将每一块交给所需的其他摘要算法（使用 64 KiB 栈缓冲避免堆分配）。
pub(crate) fn hash_mod_stream(
    mut reader: impl Read,
    mut additional: impl FnMut(&[u8]),
) -> DmcResult<(String, u64)> {
    let mut sha256 = Sha256::new();
    let mut size = 0;
    let mut buffer = [0u8; crate::storage::HASH_BUFFER_BYTES];
    loop {
        let n = match reader.read(&mut buffer) {
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            result => result?,
        };
        if n == 0 {
            break;
        }
        let chunk = &buffer[..n];
        sha256.update(chunk);
        additional(chunk);
        size += n as u64;
    }
    Ok((hex::encode(sha256.finalize()), size))
}

/// 流式哈希并提取模组展示元信息；读写前后指纹完全一致且未被链接替换时写入单文件缓存。
pub(super) fn compute_and_cache_entry(
    mut file: File,
    file_name: String,
    rel_path: String,
    canon_mods_dir: &Path,
    file_cache: Option<&ModFileCache>,
) -> DmcResult<InstalledModEntry> {
    #[cfg(test)]
    super::tests::record_installed_hash();
    #[cfg(test)]
    if let Some(cache) = file_cache {
        cache.record_computed();
    }
    let before_meta = file.metadata()?;
    let before_key = file_cache
        .and_then(|_| ModCacheKey::from_metadata(canon_mods_dir, &file_name, &before_meta));
    let modified_at = metadata_modified_unix(&before_meta);
    let (mut sha1, mut sha512) = (Sha1::new(), Sha512::new());
    let (sha256, size_bytes) = hash_mod_stream(&mut file, |chunk| {
        sha1.update(chunk);
        sha512.update(chunk);
    })?;
    let meta = if file.seek(SeekFrom::Start(0)).is_ok() {
        extract_mod_display_meta(&mut file)
    } else {
        ModDisplayMeta::default()
    };
    let sha1_hex = hex::encode(sha1.finalize());
    let sha512_hex = hex::encode(sha512.finalize());
    if let (Some(cache), Some(before_key)) = (file_cache, before_key) {
        let after_fd_key = file
            .metadata()
            .ok()
            .and_then(|m| ModCacheKey::from_metadata(canon_mods_dir, &file_name, &m));
        let after_path_key = fs::symlink_metadata(canon_mods_dir.join(&file_name))
            .ok()
            .filter(|m| m.is_file() && !is_link(m))
            .and_then(|m| ModCacheKey::from_metadata(canon_mods_dir, &file_name, &m));
        if size_bytes == before_meta.len()
            && after_fd_key.as_ref() == Some(&before_key)
            && after_path_key.as_ref() == Some(&before_key)
        {
            cache.insert(
                before_key,
                Arc::new(CachedModFile {
                    sha256: sha256.clone(),
                    sha1: sha1_hex.clone(),
                    sha512: sha512_hex.clone(),
                    display_meta: meta.clone(),
                }),
            );
        }
    }
    Ok(InstalledModEntry {
        enabled: !file_name.to_ascii_lowercase().ends_with(".disabled"),
        file_name,
        rel_path,
        size_bytes,
        sha1: sha1_hex,
        sha256,
        sha512: sha512_hex,
        modified_at,
        mod_id: meta.mod_id,
        display_name: meta.display_name,
        version: meta.version,
        description: meta.description,
        authors: meta.authors,
        icon_data_url: meta.icon_data_url,
        icon_url: None,
        mcmod_url: None,
        modrinth_url: None,
    })
}
