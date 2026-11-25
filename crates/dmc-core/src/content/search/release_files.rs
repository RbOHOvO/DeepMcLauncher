//! Modrinth 发布文件筛选、指纹匹配与下载计划。

use super::{ModrinthFile, ModrinthVersion};
use crate::types::{AssetKind, DownloadItem, HashSpec};
use crate::{DmcError, DmcResult};
use std::path::Path;

/// 核验可直接下载的主文件元数据。
pub(crate) fn downloadable(file: &ModrinthFile) -> bool {
    file.filename.to_ascii_lowercase().ends_with(".jar")
        && crate::content::mods::mod_rel(&file.filename).is_ok()
        && file_hash(file, "sha512", 128).is_some()
        && url::Url::parse(&file.url).is_ok_and(|url| {
            url.scheme() == "https"
                && url.host_str() == Some("cdn.modrinth.com")
                && url.port().is_none()
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
        })
}

/// 筛选指定算法和长度的十六进制指纹。
pub(crate) fn file_hash<'a>(
    file: &'a ModrinthFile,
    algorithm: &str,
    len: usize,
) -> Option<&'a str> {
    file.hashes
        .get(algorithm)
        .map(String::as_str)
        .filter(|h| h.len() == len && h.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// 返回唯一可安全安装的主文件。
pub(crate) fn primary_file(version: &ModrinthVersion) -> Option<&ModrinthFile> {
    let mut files = version.files.iter().filter(|file| downloadable(file));
    let first = files.next()?;
    let eligible = std::iter::once(first).chain(files);
    let mut primary = eligible.filter(|file| file.primary);
    match primary.next() {
        Some(file) if primary.next().is_none() => Some(file),
        None if version.files.iter().filter(|f| downloadable(f)).count() == 1 => Some(first),
        _ => None,
    }
}

/// 由已验证的发布元数据构造暂存下载项。
pub(crate) fn download_items(
    files: &[ModrinthFile],
    staging_dir: &Path,
) -> DmcResult<Vec<DownloadItem>> {
    files
        .iter()
        .enumerate()
        .map(|(i, file)| {
            if !downloadable(file) {
                return Err(DmcError::invalid_params(
                    "Unsafe Modrinth download metadata",
                ));
            }
            let dest_path = staging_dir.join(i.to_string()).join(&file.filename);
            Ok(DownloadItem {
                url: file.url.clone(),
                asset_kind: AssetKind::Mod,
                dest_path,
                hash: file_hash(file, "sha256", 64)
                    .map(|h| HashSpec::Sha256(h.into()))
                    .or_else(|| file_hash(file, "sha1", 40).map(|h| HashSpec::Sha1(h.into()))),
                expected_size: Some(file.size),
                allow_mirrors: false,
            })
        })
        .collect()
}

/// 按 SHA-512 定位发布中的当前文件。
pub(crate) fn current_file<'a>(
    version: &'a ModrinthVersion,
    sha512: &str,
) -> Option<&'a ModrinthFile> {
    version.files.iter().find(|file| matches_hash(file, sha512))
}

/// 比较发布文件与指定 SHA-512。
fn matches_hash(file: &ModrinthFile, sha512: &str) -> bool {
    file_hash(file, "sha512", 128).is_some_and(|value| value.eq_ignore_ascii_case(sha512))
}
