//! Java 探测匹配与外置登录组件准备（`AppCore` 辅助编排）。
//!
//! 负责本机及公共池 Java 扫描、按版本清单动态匹配至 Java 25 / Apple Silicon Rosetta 2，
//! 以及外置登录所需 `authlib-injector.jar` 的存在性校验与哈希下载。

use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio_util::sync::CancellationToken;

const JAVA_SCAN_CACHE_TTL: Duration = Duration::from_secs(300);

use crate::error::{DmcError, DmcResult};
use crate::java::{plan_java_runtime, scan_local_javas, HostPlatform, JavaMatchRequest};
use crate::types::{AssetKind, DownloadItem, HashSpec, JavaInstallPlan, JavaRuntimeInfo};

use super::AppCore;

/// 启动 JVM 前校验外置登录附加的 `-javaagent:<jar>=...` 文件存在且非空，
/// 提前返回可行动错误，避免缺失组件导致 JVM 报晦涩启动崩溃。
pub(super) fn verify_javaagent_jar_present(extra_jvm_args: &[String]) -> DmcResult<()> {
    for arg in extra_jvm_args {
        if let Some(rest) = arg.strip_prefix("-javaagent:") {
            let jar_str = rest.split('=').next().unwrap_or(rest);
            let jar_path = Path::new(jar_str);
            let valid = std::fs::metadata(jar_path)
                .map(|m| m.is_file() && m.len() > 0)
                .unwrap_or(false);
            if !valid {
                return Err(DmcError::auth_failed(format!(
                    "外置登录所需组件缺失（{}），请先下载校验 authlib-injector.jar 后重试。",
                    jar_path.display()
                ))
                .with_hint(
                    "Call `ensure_authlib_injector_jar` before launching a Yggdrasil account.",
                ));
            }
        }
    }
    Ok(())
}

impl AppCore {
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

    /// 确保 `<DataRoot>/pool/tools/authlib-injector.jar` 存在且匹配 `expected_sha256`；
    /// 缺失或校验不通过时经多源下载器自动拉取校验。
    pub async fn ensure_authlib_injector_jar(
        &self,
        download_url: &str,
        expected_sha256: &str,
        cancel: CancellationToken,
    ) -> DmcResult<PathBuf> {
        let p = self.persistent()?;
        let dest = p.paths.data_root.join("pool/tools/authlib-injector.jar");
        let spec = HashSpec::Sha256(expected_sha256.trim().to_string());
        if crate::storage::verify_file_hash(&dest, &spec)
            .await
            .unwrap_or(false)
        {
            return Ok(dest);
        }
        let item = DownloadItem {
            url: download_url.to_string(),
            asset_kind: AssetKind::Library,
            dest_path: dest.clone(),
            hash: Some(spec),
            expected_size: None,
            allow_mirrors: true,
        };
        self.downloader
            .download_one("authlib_injector", item, cancel)
            .await?;
        Ok(dest)
    }
}
