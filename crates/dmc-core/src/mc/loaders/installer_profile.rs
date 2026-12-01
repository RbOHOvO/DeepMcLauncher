//! Forge / NeoForge `install_profile.json` 模型、内嵌制品解包、变量展开与完成标记校验辅助。

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};

use serde::Deserialize;
use zip::ZipArchive;

use crate::error::{DmcError, DmcResult};
use crate::mc::manifest::maven_coord_to_rel_path;
use crate::mc::pool::{valid_segment, SharedPool};
use crate::storage::dir_handle::BoundDir;
use crate::types::{AssetKind, DownloadItem, HashSpec};

use super::super::canonical_maven_url;

pub(super) const MAX_INSTALL_PROFILE_BYTES: u64 = 4 * 1024 * 1024;
pub(super) const MAX_EMBEDDED_FILE_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Deserialize)]
pub(super) struct InstallProfile {
    #[serde(default)]
    pub data: BTreeMap<String, DataEntry>,
    #[serde(default)]
    pub processors: Vec<ProcessorSpec>,
    #[serde(default)]
    pub libraries: Vec<ProfileLibrary>,
    #[serde(default)]
    pub install: Option<LegacyInstallSpec>,
}

#[derive(Deserialize)]
pub(super) struct LegacyInstallSpec {
    #[serde(rename = "filePath")]
    pub file_path: Option<String>,
    pub path: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct DataEntry {
    pub client: String,
}

#[derive(Deserialize)]
pub(super) struct ProcessorSpec {
    #[serde(default)]
    pub sides: Option<Vec<String>>,
    pub jar: String,
    #[serde(default)]
    pub classpath: Vec<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub outputs: BTreeMap<String, String>,
}

#[derive(Deserialize)]
pub(super) struct ProfileLibrary {
    pub name: String,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub downloads: Option<ProfileDownloads>,
}

#[derive(Deserialize)]
pub(super) struct ProfileDownloads {
    pub artifact: Option<ProfileArtifact>,
}

#[derive(Deserialize)]
pub(super) struct ProfileArtifact {
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub sha1: Option<String>,
    #[serde(default)]
    pub size: Option<u64>,
}

pub(super) fn applies_to_client(sides: Option<&[String]>) -> bool {
    match sides {
        None | Some([]) => true,
        Some(list) => list.iter().any(|s| s.eq_ignore_ascii_case("client")),
    }
}

pub(super) fn is_download_mojmaps_step(args: &[String]) -> bool {
    args.windows(2)
        .any(|w| w[0] == "--task" && w[1].eq_ignore_ascii_case("DOWNLOAD_MOJMAPS"))
}

pub(super) fn collect_output_args(args: &[String], pool: &SharedPool, out: &mut BTreeSet<PathBuf>) {
    let libs = pool.libraries_dir();
    for pair in args.windows(2) {
        if matches!(pair[0].as_str(), "--output" | "--slim" | "--extra") {
            let candidate = PathBuf::from(&pair[1]);
            if candidate.starts_with(&libs) {
                out.insert(candidate);
            }
        }
    }
}

pub(super) fn resolve_data_value(
    raw: &str,
    pool: &SharedPool,
    archive: &mut ZipArchive<std::io::BufReader<File>>,
    data_root: &Path,
    temp_dir: &mut Option<BoundDir>,
) -> DmcResult<String> {
    let trimmed = raw.trim();
    if let Some(coord) = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        let rel = maven_coord_to_rel_path(coord)?;
        return Ok(pool.library_path(&rel)?.to_string_lossy().into_owned());
    }
    if let Some(lit) = trimmed
        .strip_prefix('\'')
        .and_then(|s| s.strip_suffix('\''))
    {
        return Ok(lit.to_owned());
    }
    if let Some(zip_rel) = trimmed.strip_prefix('/') {
        let relative = Path::new(zip_rel);
        if !zip_rel.split('/').all(valid_segment)
            || !relative
                .components()
                .all(|c| matches!(c, Component::Normal(_)))
        {
            return Err(DmcError::sandbox_violation("安装器数据路径不合法。"));
        }
        let bytes = read_zip_entry_opt(archive, zip_rel, MAX_EMBEDDED_FILE_BYTES)?
            .ok_or_else(|| DmcError::not_found(format!("安装器缺少数据条目 {zip_rel}。")))?;
        let dir = match temp_dir {
            Some(dir) => dir,
            None => {
                let cache = BoundDir::open_trusted_root(data_root)?
                    .ensure_subdir(Path::new("cache/tmp_installer"))?;
                temp_dir.insert(cache.child(&ulid::Ulid::new().to_string(), true)?)
            }
        };
        dir.verify()?;
        let dest = dir.target(relative, true)?;
        dest.replace(|f| Ok(f.write_all(&bytes)?))?;
        return Ok(dest.path().to_string_lossy().into_owned());
    }
    if trimmed.starts_with('\\')
        || trimmed.as_bytes().get(1) == Some(&b':')
        || trimmed.contains('\0')
        || trimmed.split('/').any(|s| matches!(s, "." | ".."))
    {
        return Err(DmcError::sandbox_violation("安装器数据路径不合法。"));
    }
    Ok(trimmed.to_owned())
}

pub(super) fn resolve_arg_token(
    raw: &str,
    data: &BTreeMap<String, String>,
    pool: &SharedPool,
) -> DmcResult<String> {
    if let Some(coord) = raw.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        let rel = maven_coord_to_rel_path(coord)?;
        return Ok(pool.library_path(&rel)?.to_string_lossy().into_owned());
    }
    let mut out = String::with_capacity(raw.len() + 16);
    let mut rest = raw;
    while let Some(start) = rest.find('{') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        if let Some(end) = after.find('}') {
            let key = &after[..end];
            if let Some(val) = data.get(key) {
                out.push_str(val);
            } else {
                out.push('{');
                out.push_str(key);
                out.push('}');
            }
            rest = &after[end + 1..];
        } else {
            out.push_str(&rest[start..]);
            return Ok(out);
        }
    }
    out.push_str(rest);
    Ok(out)
}

pub(super) fn collect_missing_profile_libraries(
    libraries: &[ProfileLibrary],
    pool: &SharedPool,
    official_maven: &str,
    verify_hashes: bool,
) -> DmcResult<Vec<DownloadItem>> {
    let mut items = Vec::new();
    let mut seen: BTreeSet<PathBuf> = BTreeSet::new();
    for lib in libraries {
        let artifact = lib.downloads.as_ref().and_then(|d| d.artifact.as_ref());
        let rel = match artifact.and_then(|a| a.path.as_deref()) {
            Some(p) if !p.is_empty() => p.to_owned(),
            _ => maven_coord_to_rel_path(&lib.name)?,
        };
        let dest = pool.library_path(&rel)?;
        let expected_size = artifact.and_then(|a| a.size);
        let expected_sha1 = artifact.and_then(|a| a.sha1.as_deref());
        if pool.verify_file(&dest, expected_size, expected_sha1, verify_hashes) {
            continue;
        }
        let url_opt = match artifact.and_then(|a| a.url.as_deref()) {
            Some("") => None,
            Some(u) => Some(canonical_maven_url(u, official_maven, &rel)),
            None => {
                let base = lib
                    .url
                    .as_deref()
                    .filter(|u| !u.is_empty())
                    .unwrap_or(official_maven);
                Some(canonical_maven_url(
                    &format!("{}/{rel}", base.trim_end_matches('/')),
                    official_maven,
                    &rel,
                ))
            }
        };
        if let Some(url) = url_opt {
            if seen.insert(dest.clone()) {
                items.push(DownloadItem {
                    url,
                    asset_kind: AssetKind::Library,
                    dest_path: dest,
                    hash: expected_sha1.map(|s| HashSpec::Sha1(s.to_owned())),
                    expected_size,
                    allow_mirrors: true,
                });
            }
        }
    }
    Ok(items)
}

fn file_matches_bytes(path: &Path, expected: &[u8]) -> bool {
    use sha2::Digest;
    if !path
        .metadata()
        .is_ok_and(|m| m.len() == expected.len() as u64)
    {
        return false;
    }
    let expected_sha = hex::encode(sha2::Sha256::digest(expected));
    crate::storage::sha256_file_sync(path).ok().as_deref() == Some(expected_sha.as_str())
}

pub(super) fn extract_embedded_maven(
    archive: &mut ZipArchive<std::io::BufReader<File>>,
    pool: &SharedPool,
    verify_hashes: bool,
) -> DmcResult<()> {
    for idx in 0..archive.len() {
        let entry = archive
            .by_index(idx)
            .map_err(|err| DmcError::invalid_params(format!("读取安装器条目失败: {err}")))?;
        if entry.is_dir() {
            continue;
        }
        let name = entry.name().replace('\\', "/");
        let Some(rel) = name.strip_prefix("maven/") else {
            continue;
        };
        if rel.is_empty() || rel.contains("..") {
            continue;
        }
        let dest = pool.library_path(rel)?;
        let size = entry.size();
        if !verify_hashes
            && dest
                .metadata()
                .is_ok_and(|m| m.is_file() && m.len() == size && size > 0)
        {
            continue;
        }
        if size > MAX_EMBEDDED_FILE_BYTES {
            return Err(DmcError::invalid_params("安装器内嵌制品超限。"));
        }
        let mut buf = Vec::with_capacity(size.min(4 * 1024 * 1024) as usize);
        entry
            .take(MAX_EMBEDDED_FILE_BYTES + 1)
            .read_to_end(&mut buf)?;
        if verify_hashes && file_matches_bytes(&dest, &buf) {
            continue;
        }
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&dest, &buf)?;
    }
    Ok(())
}

pub(super) fn extract_legacy_universal(
    archive: &mut ZipArchive<std::io::BufReader<File>>,
    legacy: &LegacyInstallSpec,
    pool: &SharedPool,
) -> DmcResult<()> {
    let (Some(file_path), Some(raw_coord)) = (legacy.file_path.as_deref(), legacy.path.as_deref())
    else {
        return Ok(());
    };
    let mut coord = raw_coord.to_owned();
    if coord.starts_with("net.minecraftforge:forge:") && coord.split(':').count() == 3 {
        coord.push_str(":universal");
    }
    let rel = maven_coord_to_rel_path(&coord)?;
    pool.library_path(&rel)?;
    let target = BoundDir::open_or_create_trusted_root(pool.pool_root())?
        .target(&Path::new("libraries").join(rel), true)?;
    let bytes = read_zip_entry_opt(archive, file_path, MAX_EMBEDDED_FILE_BYTES)?
        .filter(|bytes| !bytes.is_empty())
        .ok_or_else(|| DmcError::invalid_params("安装器缺少有效的 universal JAR。"))?;
    use sha2::Digest;
    let expected = hex::encode(sha2::Sha256::digest(&bytes));
    if let Some((mut existing, len)) = target.open()? {
        if len == bytes.len() as u64 {
            let mut hasher = sha2::Sha256::new();
            std::io::copy(&mut existing, &mut hasher)?;
            if hex::encode(hasher.finalize()) == expected {
                return Ok(());
            }
        }
    }
    target.replace(|file| Ok(file.write_all(&bytes)?))?;
    Ok(())
}

pub(super) fn read_zip_entry_opt(
    archive: &mut ZipArchive<std::io::BufReader<File>>,
    name: &str,
    max_bytes: u64,
) -> DmcResult<Option<Vec<u8>>> {
    let Some(idx) = archive.index_for_name(name) else {
        return Ok(None);
    };
    let entry = archive
        .by_index(idx)
        .map_err(|err| DmcError::invalid_params(format!("读取安装器条目 {name} 失败: {err}")))?;
    let size = entry.size();
    if size > max_bytes {
        return Err(DmcError::invalid_params("安装器条目体积超限。"));
    }
    let mut out = Vec::new();
    entry.take(max_bytes + 1).read_to_end(&mut out)?;
    if out.len() as u64 != size {
        return Err(DmcError::invalid_params("安装器条目长度与中央目录不符。"));
    }
    Ok(Some(out))
}

pub(super) async fn run_single_processor(
    java_path: &Path,
    classpath: &str,
    main_class: &str,
    step: &super::ProcessorStep,
    timeout: std::time::Duration,
    cancel: &tokio_util::sync::CancellationToken,
) -> DmcResult<()> {
    let mut cmd = tokio::process::Command::new(java_path);
    cmd.arg("-cp")
        .arg(classpath)
        .arg(main_class)
        .args(&step.args)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW

    let output = tokio::select! {
        biased;
        () = cancel.cancelled() => return Err(DmcError::cancelled("加载器处理器执行已取消。")),
        res = tokio::time::timeout(timeout, cmd.output()) => res
            .map_err(|_| DmcError::internal(format!("加载器处理器 {} 执行超时。", step.label)))?
            .map_err(|err| DmcError::internal(format!("启动加载器处理器 {} 失败: {err}", step.label)))?,
    };
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let tail = stderr.lines().rev().take(6).collect::<Vec<_>>();
        let tail = tail.into_iter().rev().collect::<Vec<_>>().join(" | ");
        return Err(DmcError::internal(format!(
            "加载器处理器 {} 执行失败（退出码 {:?}）：{tail}",
            step.label,
            output.status.code(),
        )));
    }
    Ok(())
}
