//! Forge / NeoForge 安装器本地已验真 SHA-256 凭据持久化与单次打开防 TOCTOU 离线复核。

use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use sha1::Sha1;
use sha2::{Digest, Sha256};

use super::forge::{forge_maven_version, FORGE_MAVEN_BASE_URL, FORGE_MAVEN_PATH};
use super::forge_profile::{cache_installer_bytes, read_installer_profile, MAX_INSTALLER_BYTES};
use super::neoforge::neoforge_installer_rel_path;
use crate::error::{DmcError, DmcResult, ErrorCode};
use crate::storage::dir_handle::BoundDir;
use crate::storage::metadata_dir::open_regular_nofollow;
use crate::types::{HashSpec, LoaderKind};

const VERIFIED_DIR_REL: &str = "libraries/.dmc-installer-verified";

/// 返回目标 Forge 版本候选的 `(maven_version, pool相对路径, 官方安装器URL)` 列表。
pub(crate) fn forge_installer_candidates(
    mc_version: &str,
    loader_version: &str,
) -> DmcResult<Vec<(String, String, String)>> {
    let primary = forge_maven_version(mc_version, loader_version)?;
    let suffix = format!("-{mc_version}");
    let alternate = (!primary.ends_with(&suffix)).then(|| format!("{primary}{suffix}"));
    Ok(std::iter::once(primary)
        .chain(alternate)
        .map(|ver| {
            let rel = format!("{FORGE_MAVEN_PATH}/{ver}/forge-{ver}-installer.jar");
            let url = format!("{FORGE_MAVEN_BASE_URL}/{rel}");
            (ver, rel, url)
        })
        .collect())
}

fn sidecar_file_name(rel_path: &str) -> String {
    let digest = hex::encode(Sha256::digest(rel_path.as_bytes()));
    format!("{digest}.sha256")
}

/// 返回指定加载器版本在共享池 `libraries/` 下的候选安装器相对路径列表（非 Forge/NeoForge 返回空列表）。
pub fn candidate_installer_rel_paths(
    loader: LoaderKind,
    mc_version: &str,
    loader_version: &str,
) -> DmcResult<Vec<String>> {
    match loader {
        LoaderKind::Forge => Ok(forge_installer_candidates(mc_version, loader_version)?
            .into_iter()
            .map(|(_, rel, _)| rel)
            .collect()),
        LoaderKind::NeoForge => Ok(vec![neoforge_installer_rel_path(loader_version)?]),
        _ => Ok(Vec::new()),
    }
}

/// 将已通过官方摘要核验的安装器实际 SHA-256 原子持久化到受控目录。
pub fn record_verified_installer_sha256(
    pool_dir: &Path,
    rel_path: &str,
    actual_sha256_hex: &str,
) -> DmcResult<()> {
    if !pool_dir.is_dir() {
        return Ok(());
    }
    let dir_path = pool_dir.join(VERIFIED_DIR_REL);
    let bound = BoundDir::open_or_create_trusted_root(&dir_path)?;
    let target = bound.file(Path::new(&sidecar_file_name(rel_path)))?;
    let payload = actual_sha256_hex.trim().to_ascii_lowercase();
    target.replace(|out| out.write_all(payload.as_bytes()).map_err(Into::into))
}

fn read_recorded_sha256(pool_dir: &Path, rel_path: &str) -> DmcResult<Option<String>> {
    let sidecar = pool_dir
        .join(VERIFIED_DIR_REL)
        .join(sidecar_file_name(rel_path));
    let (file, len) = match open_regular_nofollow(&sidecar) {
        Ok(pair) => pair,
        Err(err) if err.code == ErrorCode::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    if len == 0 || len > 128 {
        return Ok(None);
    }
    let mut raw = String::new();
    file.take(129).read_to_string(&mut raw)?;
    let hex_str = raw.trim().to_ascii_lowercase();
    if hex_str.len() == 64 && hex_str.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(Some(hex_str))
    } else {
        Ok(None)
    }
}

/// 核验内存中的安装器字节与期望摘要，并在同一份内存切片上提取启动配置 JSON。
pub(in crate::mc::loaders) fn verify_installer_bytes_and_profile(
    bytes: &[u8],
    expected_hash: &HashSpec,
) -> DmcResult<(Vec<u8>, String)> {
    if bytes.is_empty() || bytes.len() > MAX_INSTALLER_BYTES {
        return Err(DmcError::invalid_params(
            "加载器安装器体积为空或超过安全上限。",
        ));
    }
    let actual_sha256 = hex::encode(Sha256::digest(bytes));
    let matched = match expected_hash {
        HashSpec::Sha1(exp) => hex::encode(Sha1::digest(bytes)).eq_ignore_ascii_case(exp),
        HashSpec::Sha256(exp) => actual_sha256.eq_ignore_ascii_case(exp),
    };
    if !matched {
        return Err(DmcError::hash_mismatch(
            "加载器安装器哈希校验失败（与官方摘要不一致）。",
        ));
    }
    let profile_json = read_installer_profile(bytes)?;
    Ok((profile_json, actual_sha256))
}

/// 原子缓存已验真的安装器字节并同步写入本地已验真 SHA-256 凭据。
pub(in crate::mc::loaders) fn cache_installer_bytes_verified(
    pool_dir: &Path,
    rel_path: &str,
    dest: &Path,
    bytes: &[u8],
    actual_sha256: &str,
) -> bool {
    if !cache_installer_bytes(pool_dir, dest, bytes) {
        return false;
    }
    let _ = record_verified_installer_sha256(pool_dir, rel_path, actual_sha256);
    true
}

/// 单句柄打开磁盘安装器，核对本地已验真 SHA-256 凭据并直接从同一字节流提取启动配置 JSON（0 网络、防 TOCTOU）。
pub(crate) fn read_locally_verified_installer_profile_sync(
    pool_dir: &Path,
    rel_path: &str,
    path: &Path,
) -> DmcResult<Option<Vec<u8>>> {
    let Some(expected_sha256) = read_recorded_sha256(pool_dir, rel_path)? else {
        return Ok(None);
    };
    let (file, len) = match open_regular_nofollow(path) {
        Ok(pair) => pair,
        Err(err) if err.code == ErrorCode::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    if len == 0 || len > MAX_INSTALLER_BYTES as u64 {
        let _ = std::fs::remove_file(path);
        return Ok(None);
    }
    let mut bytes = Vec::with_capacity(usize::try_from(len).unwrap_or(0));
    file.take(MAX_INSTALLER_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    let expected = HashSpec::Sha256(expected_sha256);
    match verify_installer_bytes_and_profile(&bytes, &expected) {
        Ok((profile, _)) => Ok(Some(profile)),
        Err(_) => {
            let _ = std::fs::remove_file(path);
            Ok(None)
        }
    }
}

/// 在阻塞线程池中单句柄复核本地已验真缓存安装器并提取启动配置 JSON。
pub(in crate::mc::loaders) async fn read_locally_verified_installer_profile(
    pool_dir: &Path,
    rel_path: &str,
    path: &Path,
) -> DmcResult<Option<Vec<u8>>> {
    let (pool, rel, target) = (
        pool_dir.to_path_buf(),
        rel_path.to_owned(),
        path.to_path_buf(),
    );
    tokio::task::spawn_blocking(move || {
        read_locally_verified_installer_profile_sync(&pool, &rel, &target)
    })
    .await
    .map_err(|err| DmcError::internal(format!("本地安装器核验任务异常: {err}")))?
}

/// 统一缓存命中复核辅助：`!force_online_reverify` 时优先 0 网络复核本地已验真 SHA-256 凭据，
/// 否则或未登记凭据时向官方 Maven 查询摘要并单句柄核验落盘（网络不可达时不误删已有缓存文件）。
pub(in crate::mc::loaders) async fn try_resolve_cached_installer(
    client: &reqwest::Client,
    pool_dir: &Path,
    official_base: &str,
    rel_path: &str,
    force_online_reverify: bool,
    cancel: &tokio_util::sync::CancellationToken,
) -> DmcResult<Option<(PathBuf, Vec<u8>)>> {
    let cached_path = pool_dir.join("libraries").join(rel_path);
    if !force_online_reverify {
        if let Some(json) =
            read_locally_verified_installer_profile(pool_dir, rel_path, &cached_path).await?
        {
            return Ok(Some((cached_path, json)));
        }
    }
    if !cached_path.is_file() {
        return Ok(None);
    }
    let expected_hash = match super::installer_verify::fetch_maven_artifact_digest(
        client,
        official_base,
        rel_path,
        cancel,
    )
    .await
    {
        Ok(Some(hash)) => hash,
        Err(err) if force_online_reverify => return Err(err),
        _ => return Ok(None),
    };
    match verify_and_record_installer_archive(pool_dir, rel_path, &cached_path, &expected_hash)
        .await
    {
        Ok(json) => Ok(Some((cached_path, json))),
        Err(_) => {
            let _ = tokio::fs::remove_file(&cached_path).await;
            Ok(None)
        }
    }
}

/// 离线复核共享池中已登记本地验真凭据的安装器缓存（供 `mc.launch` 等非强刷路径零网络命中）。
pub async fn verify_cached_installer_offline(
    pool_dir: &Path,
    loader: LoaderKind,
    mc_version: &str,
    loader_version: &str,
) -> DmcResult<Option<PathBuf>> {
    Ok(
        read_verified_profile_offline(pool_dir, loader, mc_version, loader_version)
            .await?
            .map(|(path, _)| path),
    )
}

/// 返回同一份经本地凭据复核的安装器路径和内嵌配置，允许老版本安装在离线时重建补丁。
pub(crate) async fn read_verified_profile_offline(
    pool_dir: &Path,
    loader: LoaderKind,
    mc_version: &str,
    loader_version: &str,
) -> DmcResult<Option<(PathBuf, Vec<u8>)>> {
    for rel in candidate_installer_rel_paths(loader, mc_version, loader_version)? {
        let path = pool_dir.join("libraries").join(&rel);
        if let Some(json) = read_locally_verified_installer_profile(pool_dir, &rel, &path).await? {
            return Ok(Some((path, json)));
        }
    }
    Ok(None)
}

/// 同步单句柄强验磁盘安装器与官方摘要，落盘本地已验真 SHA-256 凭据并返回启动配置 JSON。
pub fn verify_and_record_installer_archive_sync(
    pool_dir: &Path,
    rel_path: &str,
    path: &Path,
    expected_hash: &HashSpec,
) -> DmcResult<Vec<u8>> {
    let (file, len) = open_regular_nofollow(path)?;
    if len == 0 || len > MAX_INSTALLER_BYTES as u64 {
        return Err(DmcError::invalid_params(
            "加载器安装器文件大小异常或超出上限。",
        ));
    }
    let mut bytes = Vec::with_capacity(usize::try_from(len).unwrap_or(0));
    file.take(MAX_INSTALLER_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    let (profile_json, actual_sha256) = verify_installer_bytes_and_profile(&bytes, expected_hash)?;
    let _ = record_verified_installer_sha256(pool_dir, rel_path, &actual_sha256);
    Ok(profile_json)
}

/// 在阻塞线程池中单句柄强验磁盘安装器、记录本地已验真凭据并返回启动配置 JSON。
pub async fn verify_and_record_installer_archive(
    pool_dir: &Path,
    rel_path: &str,
    path: &Path,
    expected_hash: &HashSpec,
) -> DmcResult<Vec<u8>> {
    let (pool, rel, target, expected) = (
        pool_dir.to_path_buf(),
        rel_path.to_owned(),
        path.to_path_buf(),
        expected_hash.clone(),
    );
    tokio::task::spawn_blocking(move || {
        verify_and_record_installer_archive_sync(&pool, &rel, &target, &expected)
    })
    .await
    .map_err(|err| DmcError::internal(format!("安装器验真落盘任务异常: {err}")))?
}

/// 读取处理器主 JAR 的 `META-INF/MANIFEST.MF` `Main-Class`（不跟随软链）。
pub(crate) fn read_jar_main_class(jar_path: &Path) -> DmcResult<String> {
    let (file, _) = open_regular_nofollow(jar_path)?;
    let mut archive = zip::ZipArchive::new(std::io::BufReader::new(file))
        .map_err(|err| DmcError::invalid_params(format!("无法打开处理器 JAR: {err}")))?;
    let Some(idx) = archive.index_for_name("META-INF/MANIFEST.MF") else {
        return Err(DmcError::invalid_params(
            "处理器 JAR 缺少 META-INF/MANIFEST.MF。",
        ));
    };
    let mut raw = Vec::new();
    archive
        .by_index(idx)
        .map_err(|err| DmcError::invalid_params(format!("读取 MANIFEST.MF 失败: {err}")))?
        .take(256 * 1024 + 1)
        .read_to_end(&mut raw)?;
    if raw.len() > 256 * 1024 {
        return Err(DmcError::invalid_params("处理器 MANIFEST.MF 体积超限。"));
    }
    let text = String::from_utf8_lossy(&raw)
        .replace("\r\n ", "")
        .replace("\n ", "");
    for line in text.lines() {
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("Main-Class") && !v.trim().is_empty() {
                return Ok(v.trim().to_owned());
            }
        }
    }
    Err(DmcError::invalid_params("处理器 JAR 清单缺少 Main-Class。"))
}

pub(crate) fn stamp_is_valid(stamp_path: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(stamp_path) else {
        return false;
    };
    let mut paths = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .peekable();
    paths.peek().is_some()
        && paths.all(|p| {
            Path::new(p)
                .metadata()
                .is_ok_and(|m| m.is_file() && m.len() > 0)
        })
}

pub(crate) fn write_stamp(
    pool: &crate::mc::pool::SharedPool,
    stamp_path: &Path,
    outputs: &[PathBuf],
    known_sha1s: &std::collections::BTreeMap<PathBuf, String>,
) -> DmcResult<()> {
    for out in outputs {
        if !super::installer_verify::single_output_valid(
            pool,
            out,
            known_sha1s.get(out).map(String::as_str),
        ) {
            let name = out
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("unknown");
            return Err(DmcError::internal(format!(
                "加载器处理器未生成有效产物：{name}"
            )));
        }
    }
    if let Some(parent) = stamp_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = stamp_path.with_extension(format!("tmp.{}", ulid::Ulid::new()));
    let mut f = std::fs::File::create(&tmp)?;
    for out in outputs {
        writeln!(f, "{}", out.display())?;
    }
    f.sync_all()?;
    drop(f);
    std::fs::rename(&tmp, stamp_path)?;
    Ok(())
}
