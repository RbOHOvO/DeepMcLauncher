//! Forge / NeoForge 安装器官方 Maven 摘要（`.sha256` / `.sha1`）查询与字节/文件强校验。
//!
//! 守住 `INV-08` 与 `P0-6`：即便大体积安装器 JAR 走镜像源加速，其期望哈希必须独立取自可信官方 Maven，
//! 缓存命中、预下载与加载器回退下载均统一执行摘要与归档完整性核验后才允许进入解析与处理器执行。

use std::io::Read;
use std::path::{Path, PathBuf};

use sha1::Sha1;
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use super::forge::{forge_installer_candidates, FORGE_MAVEN_BASE_URL};
use super::forge_profile::{read_installer_profile, MAX_INSTALLER_BYTES};
use super::neoforge::{
    neoforge_installer_rel_path, neoforge_installer_url, NEOFORGE_MAVEN_BASE_URL,
};
use crate::error::{DmcError, DmcResult};
use crate::net::{redact_url_for_diagnostics, sanitize_reqwest_error, DEFAULT_REQUEST_TIMEOUT};
use crate::storage::metadata_dir::open_regular_nofollow;
use crate::types::{HashSpec, LoaderKind, LoaderProfilePatch};

const MAX_DIGEST_TEXT_BYTES: usize = 512;

/// 官方 Maven 发布的加载器安装器可信摘要与候选坐标。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedInstallerSpec {
    /// 共享池 `libraries/` 下的相对路径（如 `net/neoforged/neoforge/21.1.90/neoforge-21.1.90-installer.jar`）。
    pub rel_path: String,
    /// 官方安装器 JAR 下载 URL（供多源下载器按 `allow_mirrors: true` 下载并强验 `hash`）。
    pub official_url: String,
    /// 从独立官方 Maven（优先 `.sha256`，回退 `.sha1`）拉取的可信哈希摘要。
    pub hash: HashSpec,
}

/// 加载器补丁解析结果及实际通过官方摘要强校验的安装器 JAR 路径（`P1-5`）。
#[derive(Debug, Clone)]
pub struct ResolvedLoaderPatch {
    /// 解析得到的启动补丁。
    pub patch: LoaderProfilePatch,
    /// Forge / NeoForge 实际命中或回退下载并通过官方摘要强校验的共享池安装器路径。
    pub verified_installer_path: Option<PathBuf>,
}

/// 将加载器配置的 `maven_base_url` 映射为独立可信的官方摘要源根地址：
/// 仅在本地回环地址（单测 Mock 服务）时保留该回环源，任何公网镜像一律强制回指官方 Maven。
pub(crate) fn trusted_official_maven_base(configured_base: &str, default_official: &str) -> String {
    if let Ok(parsed) = url::Url::parse(configured_base) {
        if matches!(
            parsed.host_str(),
            Some("127.0.0.1" | "localhost" | "[::1]" | "::1")
        ) {
            return configured_base.trim_end_matches('/').to_owned();
        }
    }
    default_official.trim_end_matches('/').to_owned()
}

/// 从 Forge / NeoForge 官方 Maven 拉取目标加载器安装器的可信哈希规格（非 Forge/NeoForge 返回 `Ok(None)`）。
pub async fn fetch_official_installer_spec(
    client: &reqwest::Client,
    loader: LoaderKind,
    mc_version: &str,
    loader_version: &str,
    cancel: &CancellationToken,
) -> DmcResult<Option<VerifiedInstallerSpec>> {
    match loader {
        LoaderKind::Forge => {
            let candidates = forge_installer_candidates(mc_version, loader_version)?;
            fetch_forge_installer_spec_from_base(client, FORGE_MAVEN_BASE_URL, &candidates, cancel)
                .await
                .map(Some)
        }
        LoaderKind::NeoForge => {
            let rel = neoforge_installer_rel_path(loader_version)?;
            let official_url = neoforge_installer_url(loader_version)?;
            let hash = fetch_maven_artifact_digest(client, NEOFORGE_MAVEN_BASE_URL, &rel, cancel)
                .await?
                .ok_or_else(|| DmcError::not_found("未找到对应的 NeoForge 官方安装器摘要。"))?;
            Ok(Some(VerifiedInstallerSpec {
                rel_path: rel,
                official_url,
                hash,
            }))
        }
        _ => Ok(None),
    }
}

pub(crate) async fn fetch_forge_installer_spec_from_base(
    client: &reqwest::Client,
    official_base: &str,
    candidates: &[(String, String, String)],
    cancel: &CancellationToken,
) -> DmcResult<VerifiedInstallerSpec> {
    let base = official_base.trim_end_matches('/');
    for (_, rel, official_url) in candidates {
        if let Some(hash) = fetch_maven_artifact_digest(client, base, rel, cancel).await? {
            return Ok(VerifiedInstallerSpec {
                rel_path: rel.clone(),
                official_url: official_url.clone(),
                hash,
            });
        }
    }
    Err(DmcError::not_found("未找到对应的 Forge 官方安装器摘要。"))
}

/// 从指定可信 Maven 根查询构件的 `.sha256`（优先）或 `.sha1` 摘要文件。
pub(crate) async fn fetch_maven_artifact_digest(
    client: &reqwest::Client,
    official_base: &str,
    rel_path: &str,
    cancel: &CancellationToken,
) -> DmcResult<Option<HashSpec>> {
    let base = official_base.trim_end_matches('/');
    let sha256_url = format!("{base}/{rel_path}.sha256");
    if let Some(raw) = fetch_optional_small_text(client, &sha256_url, cancel).await? {
        let hex = parse_digest_token(&raw, 64)
            .ok_or_else(|| DmcError::invalid_params("官方安装器 SHA-256 摘要格式无效。"))?;
        return Ok(Some(HashSpec::Sha256(hex)));
    }
    let sha1_url = format!("{base}/{rel_path}.sha1");
    if let Some(raw) = fetch_optional_small_text(client, &sha1_url, cancel).await? {
        let hex = parse_digest_token(&raw, 40)
            .ok_or_else(|| DmcError::invalid_params("官方安装器 SHA-1 摘要格式无效。"))?;
        return Ok(Some(HashSpec::Sha1(hex)));
    }
    Ok(None)
}

async fn fetch_optional_small_text(
    client: &reqwest::Client,
    url: &str,
    cancel: &CancellationToken,
) -> DmcResult<Option<String>> {
    let fut = async {
        let mut resp = client
            .get(url)
            .timeout(DEFAULT_REQUEST_TIMEOUT)
            .send()
            .await
            .map_err(|err| sanitize_reqwest_error("Official installer digest GET failed", &err))?;
        match resp.status() {
            reqwest::StatusCode::NOT_FOUND => return Ok(None),
            status if !status.is_success() => {
                return Err(DmcError::network(format!(
                    "GET {} returned HTTP {}",
                    redact_url_for_diagnostics(url),
                    status.as_u16()
                )))
            }
            _ => {}
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|err| sanitize_reqwest_error("Reading official digest failed", &err))?
        {
            if chunk.len() > MAX_DIGEST_TEXT_BYTES.saturating_sub(bytes.len()) {
                return Err(DmcError::invalid_params("Oversized installer digest file"));
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
    };
    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(DmcError::cancelled("Installer digest request cancelled")),
        res = fut => res,
    }
}

fn parse_digest_token(raw: &str, expected_hex_len: usize) -> Option<String> {
    let token = raw.split_whitespace().next()?.trim();
    (token.len() == expected_hex_len && token.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| token.to_ascii_lowercase())
}

/// 核验内存中的安装器 JAR 字节是否匹配官方摘要，且包含合法的启动配置 JSON。
pub fn verify_installer_bytes(bytes: &[u8], expected_hash: &HashSpec) -> DmcResult<()> {
    if bytes.is_empty() || bytes.len() > MAX_INSTALLER_BYTES {
        return Err(DmcError::invalid_params(
            "加载器安装器体积为空或超过安全上限。",
        ));
    }
    let matched = match expected_hash {
        HashSpec::Sha1(exp) => hex::encode(Sha1::digest(bytes)).eq_ignore_ascii_case(exp),
        HashSpec::Sha256(exp) => hex::encode(Sha256::digest(bytes)).eq_ignore_ascii_case(exp),
    };
    if !matched {
        return Err(DmcError::hash_mismatch(
            "加载器安装器哈希校验失败（与官方摘要不一致）。",
        ));
    }
    let _ = read_installer_profile(bytes)?;
    Ok(())
}

/// 同步核验磁盘上的安装器文件（禁止跟随软链，强验官方摘要与 ZIP 启动配置）。
pub fn verify_installer_archive_sync(path: &Path, expected_hash: &HashSpec) -> DmcResult<()> {
    let (file, len) = open_regular_nofollow(path)?;
    if len == 0 || len > MAX_INSTALLER_BYTES as u64 {
        return Err(DmcError::invalid_params(
            "加载器安装器文件大小异常或超出上限。",
        ));
    }
    let mut bytes = Vec::with_capacity(usize::try_from(len).unwrap_or(0));
    file.take(MAX_INSTALLER_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    verify_installer_bytes(&bytes, expected_hash)
}

/// 在阻塞线程池中核验磁盘上的加载器安装器文件。
pub async fn verify_installer_archive(path: &Path, expected_hash: &HashSpec) -> DmcResult<()> {
    let path = path.to_path_buf();
    let expected = expected_hash.clone();
    tokio::task::spawn_blocking(move || verify_installer_archive_sync(&path, &expected))
        .await
        .map_err(|err| DmcError::internal(format!("安装器哈希核验任务异常: {err}")))?
}

/// 从 `install_profile.json` 与可选内嵌 `version.json` 收集已知库文件的 `(共享池绝对路径, SHA-1)` 映射。
pub(crate) fn collect_known_library_sha1s(
    profile_bytes: &[u8],
    version_bytes: Option<&[u8]>,
    pool: &crate::mc::pool::SharedPool,
) -> std::collections::BTreeMap<PathBuf, String> {
    #[derive(serde::Deserialize)]
    struct LibList {
        #[serde(default)]
        libraries: Vec<LibItem>,
    }
    #[derive(serde::Deserialize)]
    struct LibItem {
        name: String,
        #[serde(default)]
        downloads: Option<LibDownloads>,
    }
    #[derive(serde::Deserialize)]
    struct LibDownloads {
        artifact: Option<LibArtifact>,
    }
    #[derive(serde::Deserialize)]
    struct LibArtifact {
        #[serde(default)]
        path: Option<String>,
        #[serde(default)]
        sha1: Option<String>,
    }

    let mut map = std::collections::BTreeMap::new();
    for raw in [Some(profile_bytes), version_bytes].into_iter().flatten() {
        let Ok(parsed) = serde_json::from_slice::<LibList>(raw) else {
            continue;
        };
        for lib in parsed.libraries {
            let Some(art) = lib.downloads.and_then(|d| d.artifact) else {
                continue;
            };
            let Some(sha) = art.sha1.filter(|s| !s.is_empty()) else {
                continue;
            };
            let Ok(rel) = (match art.path.as_deref() {
                Some(p) if !p.is_empty() => Ok(p.to_owned()),
                _ => crate::mc::manifest::maven_coord_to_rel_path(&lib.name),
            }) else {
                continue;
            };
            if let Ok(dest) = pool.library_path(&rel) {
                map.entry(dest).or_insert(sha);
            }
        }
    }
    map
}

/// 在阻塞线程池中核验处理器单步产物完整性。
pub(crate) async fn step_outputs_intact_async(
    pool: &crate::mc::pool::SharedPool,
    step: &super::installer_runner::ProcessorStep,
    known_sha1s: &std::collections::BTreeMap<PathBuf, String>,
) -> DmcResult<bool> {
    let pool = pool.clone();
    let checks: Vec<_> = step_output_checks(step, known_sha1s)
        .map(|(path, sha1)| (path.to_owned(), sha1.map(str::to_owned)))
        .collect();
    tokio::task::spawn_blocking(move || {
        !checks.is_empty()
            && checks
                .iter()
                .all(|(path, sha1)| single_output_valid(&pool, path, sha1.as_deref()))
    })
    .await
    .map_err(|err| DmcError::internal(format!("核验处理器产物任务异常: {err}")))
}

/// 检验单个客户端处理器步骤的全部声明输出（含无显式 SHA-1 的 `--output`/`--slim`/`--extra` JAR 结构）。
pub(crate) fn step_outputs_intact(
    pool: &crate::mc::pool::SharedPool,
    step: &super::installer_runner::ProcessorStep,
    known_sha1s: &std::collections::BTreeMap<PathBuf, String>,
) -> bool {
    (!step.outputs.is_empty() || !step.arg_outputs.is_empty())
        && step_output_checks(step, known_sha1s)
            .all(|(path, sha1)| single_output_valid(pool, path, sha1))
}

fn step_output_checks<'a>(
    step: &'a super::installer_runner::ProcessorStep,
    known_sha1s: &'a std::collections::BTreeMap<PathBuf, String>,
) -> impl Iterator<Item = (&'a Path, Option<&'a str>)> {
    let declared = step
        .outputs
        .iter()
        .map(|(p, sha1)| (p.as_path(), Some(sha1.as_str())));
    let arguments = step
        .arg_outputs
        .iter()
        .map(|p| (p.as_path(), known_sha1s.get(p).map(String::as_str)));
    declared.chain(arguments)
}

pub(crate) fn single_output_valid(
    pool: &crate::mc::pool::SharedPool,
    out_path: &Path,
    expected_sha1: Option<&str>,
) -> bool {
    if let Some(sha1) = expected_sha1 {
        return if out_path.starts_with(pool.pool_root()) {
            pool.verify_file(out_path, None, Some(sha1), true)
        } else {
            crate::mc::pool::verify_file_integrity(out_path, None, Some(sha1), true)
        };
    }
    let opened = if out_path.starts_with(pool.pool_root()) {
        pool.open_pool_file(out_path)
    } else {
        open_regular_nofollow(out_path).ok()
    };
    let Some((file, len)) = opened else {
        return false;
    };
    if len == 0 {
        return false;
    }
    if out_path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("jar") || e.eq_ignore_ascii_case("zip"))
    {
        return zip::ZipArchive::new(std::io::BufReader::new(file)).is_ok();
    }
    true
}

/// 在 `verify_hashes = true` 模式下核验处理器全部预期产物（清单 SHA-1、非空普通文件及无哈希 JAR 结构完整性）。
pub(crate) fn processor_outputs_need_repair(
    pool: &crate::mc::pool::SharedPool,
    steps: &[super::installer_runner::ProcessorStep],
    expected_outputs: &std::collections::BTreeSet<PathBuf>,
    known_sha1s: &std::collections::BTreeMap<PathBuf, String>,
    stamp_ok: bool,
) -> bool {
    if !stamp_ok {
        return true;
    }
    if steps.iter().any(|s| {
        (!s.outputs.is_empty() || !s.arg_outputs.is_empty())
            && !step_outputs_intact(pool, s, known_sha1s)
    }) {
        return true;
    }
    expected_outputs
        .iter()
        .any(|p| !single_output_valid(pool, p, known_sha1s.get(p).map(String::as_str)))
}
