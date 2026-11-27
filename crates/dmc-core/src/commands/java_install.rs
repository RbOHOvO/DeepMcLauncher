//! 受管 Java 运行时下载，发布前实测可执行文件和主版本。

use std::path::{Path, PathBuf};

use serde_json::{json, Value};
use sha1::{Digest, Sha1};
use tokio_util::sync::CancellationToken;

use crate::commands::schema_gui::InstallJavaParams;
use crate::commands::{cancelled, check_cancel, Invocation};
use crate::java::archive::{commit_staging_dir, create_staging_dir};
use crate::java::{
    adoptium_assets_api_url, install_java_archive_from_url, install_mojang_runtime_manifest,
    probe_java_binary, runtime_install_dir, AdoptiumAssetEntry, ArchiveFormat, HostOs,
    HostPlatform, MojangRuntimeCatalog, MojangRuntimeFileManifest, MOJANG_JAVA_RUNTIMES_URL,
};
use crate::net::{redact_url_for_diagnostics, sanitize_reqwest_error, DEFAULT_REQUEST_TIMEOUT};
use crate::{DmcError, DmcResult, ErrorCode, JavaRuntimeInfo, TargetArch};

/// 下载、哈希校验并原子解压受管 Java 运行时至 `<DataRoot>/pool/runtimes/`（优先 Mojang 清单，回退 Adoptium v3）。
pub(in crate::commands) async fn install_java(
    ctx: Invocation<'_>,
    p: InstallJavaParams,
) -> DmcResult<Value> {
    check_cancel(&ctx.cancel)?;
    if !(1..=99).contains(&p.major_version) {
        return Err(DmcError::invalid_params(
            "major_version 必须在 1..=99 范围内。",
        ));
    }
    let host = HostPlatform::current();
    let target_arch = p.arch.unwrap_or(host.arch);
    let data_root = ctx.core().paths()?.data_root.clone();
    let http = ctx.core().net_client().current_http();

    let installed = match try_install_mojang_java(
        &ctx,
        &http,
        &data_root,
        host.os,
        target_arch,
        p.component.as_deref(),
        p.major_version,
    )
    .await
    {
        Ok(Some((runtime, install_dir))) => (runtime, install_dir, "mojang_runtime"),
        Err(err) if err.code == ErrorCode::Cancelled || p.component.is_some() => return Err(err),
        Ok(None) | Err(_) => {
            let (runtime, install_dir) = install_adoptium_java(
                &ctx,
                &http,
                &data_root,
                host.os,
                target_arch,
                p.major_version,
            )
            .await?;
            (runtime, install_dir, "adoptium_temurin")
        }
    };
    ctx.core().meta_cache().invalidate_java();
    Ok(json!({
        "java_path": installed.0.path,
        "install_dir": installed.1,
        "major_version": installed.0.major_version,
        "arch": target_arch,
        "source": installed.2,
        "runtime": installed.0,
    }))
}

async fn try_install_mojang_java(
    ctx: &Invocation<'_>,
    http: &reqwest::Client,
    data_root: &Path,
    os: HostOs,
    arch: TargetArch,
    component: Option<&str>,
    major: u32,
) -> DmcResult<Option<(JavaRuntimeInfo, PathBuf)>> {
    let catalog_bytes = fetch_bytes(http, MOJANG_JAVA_RUNTIMES_URL, None, &ctx.cancel).await?;
    let catalog: MojangRuntimeCatalog = serde_json::from_slice(&catalog_bytes)?;
    let Some((comp_name, entry)) = catalog.resolve_entry(os, arch, component, major)? else {
        return Ok(None);
    };
    let mf_bytes = fetch_bytes(
        http,
        &entry.manifest.url,
        Some(&entry.manifest.sha1),
        &ctx.cancel,
    )
    .await?;
    let manifest: MojangRuntimeFileManifest = serde_json::from_slice(&mf_bytes)?;
    let dest_dir = runtime_install_dir(data_root, comp_name, arch);
    let stage = make_runtime_stage(&dest_dir).await?;
    let result =
        install_mojang_runtime_manifest(http, &manifest, &stage, os, ctx.cancel.clone()).await;
    let runtime = check_and_publish_runtime(result, &stage, &dest_dir, major, &ctx.cancel).await?;
    Ok(Some((runtime, dest_dir)))
}

async fn install_adoptium_java(
    ctx: &Invocation<'_>,
    http: &reqwest::Client,
    data_root: &Path,
    os: HostOs,
    arch: TargetArch,
    major: u32,
) -> DmcResult<(JavaRuntimeInfo, PathBuf)> {
    let api_url = adoptium_assets_api_url(major, os, arch);
    let raw = fetch_bytes(http, &api_url, None, &ctx.cancel).await?;
    let assets: Vec<AdoptiumAssetEntry> = serde_json::from_slice(&raw)?;
    let pkg = &assets
        .first()
        .ok_or_else(|| {
            DmcError::not_found(format!("Adoptium 未找到 Java {major} ({arch:?}) 安装包。"))
        })?
        .binary
        .package;
    let format = if pkg.name.to_ascii_lowercase().ends_with(".zip") {
        ArchiveFormat::Zip
    } else {
        ArchiveFormat::TarGz
    };
    let dest_dir = runtime_install_dir(data_root, &format!("temurin-{major}"), arch);
    let stage = make_runtime_stage(&dest_dir).await?;
    let result = install_java_archive_from_url(
        http,
        &pkg.link,
        Some(&pkg.checksum),
        format,
        &stage,
        os,
        ctx.cancel.clone(),
    )
    .await;
    let runtime = check_and_publish_runtime(result, &stage, &dest_dir, major, &ctx.cancel).await?;
    Ok((runtime, dest_dir))
}

async fn fetch_bytes(
    http: &reqwest::Client,
    url: &str,
    expected_sha1: Option<&str>,
    cancel: &tokio_util::sync::CancellationToken,
) -> DmcResult<Vec<u8>> {
    let resp = tokio::select! {
        biased;
        () = cancel.cancelled() => return Err(cancelled()),
        res = http.get(url).timeout(DEFAULT_REQUEST_TIMEOUT).send() => {
            res.map_err(|e| sanitize_reqwest_error("拉取 Java 运行时元数据失败", &e))?
        }
    };
    if !resp.status().is_success() {
        return Err(DmcError::network(format!(
            "GET {} 返回 HTTP {}",
            redact_url_for_diagnostics(url),
            resp.status().as_u16()
        )));
    }
    let bytes = tokio::select! {
        biased;
        () = cancel.cancelled() => return Err(cancelled()),
        res = resp.bytes() => {
            res.map_err(|e| sanitize_reqwest_error("读取 Java 运行时元数据失败", &e))?
        }
    };
    if let Some(exp) = expected_sha1 {
        let actual = hex::encode(Sha1::digest(&bytes));
        if !actual.eq_ignore_ascii_case(exp.trim()) {
            return Err(DmcError::hash_mismatch(
                "Java 运行时清单 SHA-1 校验不匹配。",
            ));
        }
    }
    Ok(bytes.to_vec())
}
async fn make_runtime_stage(destination: &Path) -> DmcResult<PathBuf> {
    let destination = destination.to_owned();
    tokio::task::spawn_blocking(move || create_staging_dir(&destination))
        .await
        .map_err(|err| DmcError::internal(format!("准备 Java 暂存目录失败: {err}")))?
}

async fn check_and_publish_runtime(
    result: DmcResult<PathBuf>,
    stage: &Path,
    destination: &Path,
    major: u32,
    cancel: &CancellationToken,
) -> DmcResult<JavaRuntimeInfo> {
    let verified = async {
        let java = result?;
        let mut runtime = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(cancelled()),
            result = probe_java_binary(&java, true) => result?,
        };
        if runtime.major_version != major {
            return Err(DmcError::invalid_params(format!(
                "Java 主版本不匹配：请求 {major}，实测 {}。",
                runtime.major_version
            )));
        }
        let relative = java
            .strip_prefix(stage)
            .map_err(|_| DmcError::internal("Java 可执行文件不在暂存目录内。"))?;
        runtime.path = destination.join(relative);
        check_cancel(cancel)?;
        let (stage, destination) = (stage.to_owned(), destination.to_owned());
        tokio::task::spawn_blocking(move || commit_staging_dir(&stage, &destination))
            .await
            .map_err(|err| DmcError::internal(format!("发布 Java 运行时失败: {err}")))??;
        Ok(runtime)
    }
    .await;
    if verified.is_err() {
        let _ = tokio::fs::remove_dir_all(stage).await;
    }
    verified
}

#[cfg(test)]
#[path = "java_install_tests.rs"]
mod tests;
