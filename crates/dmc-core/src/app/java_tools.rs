//! Java 探测匹配与外置登录组件准备（`AppCore` 辅助编排）。
//!
//! 负责本机及公共池 Java 扫描、按版本清单动态匹配至 Java 25 / Apple Silicon Rosetta 2，
//! 以及外置登录所需 `authlib-injector.jar` 的存在性校验与哈希下载。

use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio_util::sync::CancellationToken;

const JAVA_SCAN_CACHE_TTL: Duration = Duration::from_secs(300);

use crate::error::{DmcError, DmcResult, ErrorCode};
use crate::java::platform::detect_rosetta_status_async;
use crate::java::{
    ensure_rosetta_ready, plan_java_runtime, scan_local_javas, HostPlatform, JavaMatchRequest,
};
use crate::mc::VersionJson;
use crate::types::{
    AssetKind, DownloadItem, HashSpec, InstanceConfig, JavaInstallPlan, JavaMode, JavaRuntimeInfo,
};

use super::AppCore;

/// 外置登录组件的固定官方发布版本。
pub const AUTHLIB_INJECTOR_VERSION: &str = "1.2.8";
/// 此版本的官方下载地址，支持 BMCLAPI 镜像改写。
pub const AUTHLIB_INJECTOR_DOWNLOAD_URL: &str =
    "https://authlib-injector.yushi.moe/artifact/56/authlib-injector-1.2.8.jar";
/// 此版本官方 JAR 的固定 SHA-256 摘要。
pub const AUTHLIB_INJECTOR_SHA256: &str =
    "9c7f4343e6c82034958ffb48c14a2cb0c85928be7283103ce17da00c6d5a7b10";

const INJECTOR_RETRY_HINT: &str = "retry_action=authlib_injector";

/// 外置账号提供方和启动校验共用的组件安装位置。
pub(super) fn managed_injector_path(data_root: &Path) -> PathBuf {
    data_root.join("pool/tools/authlib-injector.jar")
}

fn javaagent_paths(args: &[String]) -> impl Iterator<Item = &Path> {
    args.iter().filter_map(|arg| {
        let rest = arg.strip_prefix("-javaagent:")?;
        Some(Path::new(
            rest.split_once('=').map_or(rest, |(path, _)| path),
        ))
    })
}

async fn injector_matches(path: &Path, digest: &str) -> bool {
    if !tokio::fs::metadata(path)
        .await
        .is_ok_and(|meta| meta.is_file() && meta.len() > 0)
    {
        return false;
    }
    crate::storage::verify_file_hash(path, &HashSpec::Sha256(digest.to_owned()))
        .await
        .unwrap_or(false)
}

/// 核验受管组件的固定摘要，其他 Java 代理只要求文件存在且非空。
async fn verify_javaagent_jar_present(path: &Path, managed_path: &Path) -> DmcResult<()> {
    if path == managed_path {
        if !injector_matches(path, AUTHLIB_INJECTOR_SHA256).await {
            return Err(DmcError::auth_failed(
                "外置皮肤站组件 authlib-injector.jar 缺失或 SHA-256 校验失败，请重新下载组件。",
            )
            .with_hint(INJECTOR_RETRY_HINT));
        }
    } else if !tokio::fs::metadata(path)
        .await
        .is_ok_and(|m| m.is_file() && m.len() > 0)
    {
        return Err(DmcError::auth_failed(format!(
            "Java 代理文件缺失或为空，请检查文件 {}。",
            path.display()
        )));
    }
    Ok(())
}

impl AppCore {
    /// 按账号实际使用的 Java 代理准备文件，只在受管组件校验失败时下载修复。
    pub(super) async fn prepare_launch_javaagents(
        &self,
        args: &[String],
        cancel: &CancellationToken,
    ) -> DmcResult<()> {
        let managed_path = managed_injector_path(&self.paths()?.data_root);
        for path in javaagent_paths(args) {
            match verify_javaagent_jar_present(path, &managed_path).await {
                Err(_) if path == managed_path => {
                    self.ensure_default_authlib_injector_jar(cancel.child_token())
                        .await?;
                }
                result => result?,
            }
        }
        Ok(())
    }

    /// 实时扫描本机系统路径与 `<DataRoot>/pool/runtimes/` 下已安装的 Java 运行时并刷新热缓存。
    pub async fn probe_local_java(&self) -> DmcResult<Vec<JavaRuntimeInfo>> {
        let data_root = self
            .persistent
            .as_ref()
            .map(|p| p.paths.data_root.as_path());
        let list = scan_local_javas(data_root).await;
        self.meta_cache().put_java(&list);
        Ok(list)
    }

    /// 优先返回热缓存中的本机 Java 列表（0ms），未命中或过期时再执行扫描（供 `java.list` 复用）。
    pub async fn probe_local_java_cached(&self) -> DmcResult<Vec<JavaRuntimeInfo>> {
        if let Some(cached) = self.meta_cache().get_java(JAVA_SCAN_CACHE_TTL) {
            return Ok(cached);
        }
        self.probe_local_java().await
    }

    /// 扫描本机 Java 并为目标 Minecraft 版本生成元数据驱动匹配/自动安装计划。
    pub async fn match_java_for_mc(
        &self,
        mc_version: &str,
        required_major: u32,
        component_name: Option<&str>,
    ) -> DmcResult<JavaInstallPlan> {
        let installed = self.probe_local_java().await?;
        self.match_java_with_installed(mc_version, required_major, component_name, &installed)
    }

    /// 基于调用方已扫描好的 Java 列表直接规划匹配结果（避免启动流程重复探测）。
    pub fn match_java_with_installed(
        &self,
        mc_version: &str,
        required_major: u32,
        component_name: Option<&str>,
        installed: &[JavaRuntimeInfo],
    ) -> DmcResult<JavaInstallPlan> {
        let host = HostPlatform::current();
        plan_java_runtime(
            &JavaMatchRequest {
                mc_version: mc_version.to_string(),
                required_java_major: required_major,
                mojang_component: component_name.map(str::to_string),
                host,
            },
            installed,
        )
    }

    /// 为正式启动解析目标 Java 可执行文件：自定义路径直接复用；自动模式优先热缓存并异步核验文件存在，
    /// 未命中或磁盘已变动时再全量扫描，随后检查 Apple Silicon Rosetta 2 就绪态。
    pub(super) async fn resolve_launch_java(
        &self,
        instance: &InstanceConfig,
        version: &VersionJson,
        host: HostPlatform,
        cancel: &CancellationToken,
    ) -> DmcResult<PathBuf> {
        if instance.runtime.java_mode == JavaMode::Custom
            && !instance.runtime.java_path.trim().is_empty()
        {
            return Ok(PathBuf::from(&instance.runtime.java_path));
        }
        let mc_ver = &instance.game.mc_version;
        let required = version.required_java_major();
        let component = version.java_component();
        let cached_plan = if let Some(cached) = self.meta_cache().get_java(JAVA_SCAN_CACHE_TTL) {
            let plan = self.match_java_with_installed(mc_ver, required, component, &cached)?;
            match &plan.existing_match {
                Some(matched)
                    if tokio::fs::metadata(&matched.path)
                        .await
                        .is_ok_and(|m| m.is_file()) =>
                {
                    Some(plan)
                }
                _ => None,
            }
        } else {
            None
        };
        let plan = match cached_plan {
            Some(plan) => plan,
            None => {
                let installed = tokio::select! {
                    biased;
                    () = cancel.cancelled() => {
                        return Err(DmcError::cancelled("Launch cancelled during Java runtime scan"));
                    }
                    res = self.probe_local_java() => res?,
                };
                self.match_java_with_installed(mc_ver, required, component, &installed)?
            }
        };
        if plan.requires_rosetta {
            let status = detect_rosetta_status_async(host).await?;
            ensure_rosetta_ready(&plan, &status)?;
        }
        plan.existing_match.map(|j| j.path).ok_or_else(|| {
            DmcError::not_found(format!(
                "No local Java {} ({:?}) runtime found for Minecraft {}",
                plan.required_major, plan.target_arch, mc_ver
            ))
        })
    }

    /// 返回已经通过官方摘要校验的本地组件路径，供重试命令报告缓存命中。
    pub(crate) async fn cached_default_authlib_injector(&self) -> DmcResult<Option<PathBuf>> {
        let path = managed_injector_path(&self.paths()?.data_root);
        Ok(injector_matches(&path, AUTHLIB_INJECTOR_SHA256)
            .await
            .then_some(path))
    }

    /// 为外置登录准备经过官方固定摘要校验的受管组件。
    pub async fn ensure_default_authlib_injector_jar(
        &self,
        cancel: CancellationToken,
    ) -> DmcResult<PathBuf> {
        self.ensure_authlib_injector_jar(
            AUTHLIB_INJECTOR_DOWNLOAD_URL,
            AUTHLIB_INJECTOR_SHA256,
            cancel,
        )
        .await
        .map_err(|err| {
            let message = match err.code {
                ErrorCode::Cancelled => {
                    "已取消下载外置皮肤站组件 authlib-injector.jar，可稍后重试。"
                }
                ErrorCode::PausedNoMirror => {
                    "外置皮肤站组件 authlib-injector.jar 缺失或损坏，请开启下载源后重试。"
                }
                ErrorCode::HashMismatch => {
                    "下载的外置皮肤站组件 authlib-injector.jar 未通过 SHA-256 校验，请重试。"
                }
                ErrorCode::DiskFull => {
                    "磁盘空间不足，无法保存外置皮肤站组件 authlib-injector.jar，请清理空间后重试。"
                }
                _ => "无法准备外置皮肤站组件 authlib-injector.jar，请检查网络和数据目录后重试。",
            };
            DmcError {
                message: message.into(),
                ..err
            }
            .with_hint(INJECTOR_RETRY_HINT)
        })
    }

    /// 确保 `<DataRoot>/pool/tools/authlib-injector.jar` 存在且匹配 `expected_sha256`；
    /// 缺失或校验不通过时经多源下载器自动拉取校验。
    pub async fn ensure_authlib_injector_jar(
        &self,
        download_url: &str,
        expected_sha256: &str,
        cancel: CancellationToken,
    ) -> DmcResult<PathBuf> {
        let dest = managed_injector_path(&self.paths()?.data_root);
        if injector_matches(&dest, expected_sha256).await {
            return Ok(dest);
        }
        let item = DownloadItem {
            url: download_url.to_string(),
            asset_kind: AssetKind::Library,
            dest_path: dest.clone(),
            hash: Some(HashSpec::Sha256(expected_sha256.trim().into())),
            expected_size: None,
            allow_mirrors: true,
        };
        self.downloader
            .download_one("authlib_injector", item, cancel)
            .await?;
        Ok(dest)
    }
}

#[cfg(test)]
#[path = "java_tools_tests.rs"]
mod tests;
