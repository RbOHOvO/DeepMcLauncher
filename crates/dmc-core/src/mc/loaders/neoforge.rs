//! NeoForge 模组加载器（`NeoForgeLoader`）：Maven `maven-metadata.xml` 解析、两段/三段 MC 版本前缀匹配与引导配置。
//!
//! 负责从 NeoForge Maven 仓库拉取可用版本并按规则精确筛选，同时支持优先采用远端预展开
//! `profile.json` 或回退生成标准 `BootstrapLauncher` 安装补丁。

use std::path::PathBuf;

use async_trait::async_trait;
use tokio_util::sync::CancellationToken;

use super::{
    canonical_maven_url, default_http_client, fetch_text_cancellable, StandardProfileJson,
};
use crate::error::{DmcError, DmcResult, ErrorCode};
use crate::mc::manifest::maven_coord_to_rel_path;
use crate::net::NetClient;
use crate::storage::locks::validate_version_segment;
use crate::traits::ModLoader;
use crate::types::{
    LoaderInstallRequest, LoaderKind, LoaderLibrary, LoaderProfilePatch, LoaderVersion,
};

/// NeoForge 官方 Maven Releases 仓库根地址。
pub const NEOFORGE_MAVEN_BASE_URL: &str = "https://maven.neoforged.net/releases";

/// 基于 NeoForge Maven 元数据与 `BootstrapLauncher` 规范的 NeoForge 模组加载器实现。
#[derive(Debug, Clone)]
pub struct NeoForgeLoader {
    client: reqwest::Client,
    maven_base_url: String,
}

impl NeoForgeLoader {
    /// 使用默认 HTTP 客户端与 NeoForge 官方 Maven 地址构造加载器。
    pub fn new() -> Self {
        Self {
            client: default_http_client(),
            maven_base_url: NEOFORGE_MAVEN_BASE_URL.to_string(),
        }
    }

    /// 复用全局 `NetClient`（继承代理、超时与 DoH 配置）构造 NeoForge 加载器。
    pub fn from_net_client(net_client: &NetClient) -> Self {
        Self {
            client: net_client.http().clone(),
            maven_base_url: NEOFORGE_MAVEN_BASE_URL.to_string(),
        }
    }

    /// 使用自定义 HTTP 客户端与 Maven 根地址构造加载器（用于镜像切换或单测 Mock）。
    pub fn with_base_url(client: reqwest::Client, maven_base_url: impl Into<String>) -> Self {
        Self {
            client,
            maven_base_url: maven_base_url.into(),
        }
    }

    /// 拉取完整 `maven-metadata.xml` 中的全部 NeoForge 版本号，供上层跨 MC 版本复用过滤。
    pub async fn fetch_all_versions(&self, cancel: &CancellationToken) -> DmcResult<Vec<String>> {
        let base = self.maven_base_url.trim_end_matches('/');
        let url = format!("{base}/net/neoforged/neoforge/maven-metadata.xml");
        let xml = fetch_text_cancellable(&self.client, &url, cancel).await?;
        Ok(parse_maven_metadata_versions(&xml))
    }
}

/// 将完整 NeoForge Maven 版本号列表按目标 MC 版本过滤并转为降序 `LoaderVersion`。
pub fn filter_neoforge_versions(all_versions: &[String], mc_version: &str) -> Vec<LoaderVersion> {
    let mut list: Vec<LoaderVersion> = all_versions
        .iter()
        .filter(|ver| neoforge_matches_mc_version(ver, mc_version))
        .map(|ver| {
            let lower = ver.to_ascii_lowercase();
            let stable = !lower.contains("beta") && !lower.contains("alpha");
            LoaderVersion {
                version: ver.clone(),
                mc_version: mc_version.to_string(),
                stable,
                released_at: None,
            }
        })
        .collect();
    // Maven XML 通常按发布时间升序排列，反转后让最新版本排在列表最前供前端默认选中。
    list.reverse();
    list
}

impl Default for NeoForgeLoader {
    fn default() -> Self {
        Self::new()
    }
}

/// 从 Maven `maven-metadata.xml` 中顺序提取所有 `<version>...</version>` 版本号文本。
pub fn parse_maven_metadata_versions(xml: &str) -> Vec<String> {
    let mut versions = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find("<version>") {
        let after_start = &rest[start + "<version>".len()..];
        let Some(end) = after_start.find("</version>") else {
            break;
        };
        let ver = after_start[..end].trim();
        if !ver.is_empty() {
            versions.push(ver.to_string());
        }
        rest = &after_start[end + "</version>".len()..];
    }
    versions
}

/// 判断 NeoForge 版本号是否匹配目标 Minecraft 版本。
///
/// NeoForge 版本前缀映射规则：
/// - 两段式 `1.X`（如 `1.21`）必须映射为 `21.0.`，绝不能简写为 `21.`，否则会把 `1.21.1`（`21.1.x`）与 `1.21.4`（`21.4.x`）误混进来；
/// - 三段式 `1.X.Y`（如 `1.21.1`）去头 `"1."` 映射为 `21.1.`；
/// - 新年份版本（如 `26.1`）直接保留完整前缀映射为 `26.1.`。
pub fn neoforge_matches_mc_version(neoforge_version: &str, mc_version: &str) -> bool {
    let trimmed = mc_version.trim();
    if trimmed.is_empty() {
        return true;
    }
    // 关键规则：MC `1.21` 对应 NeoForge `21.0.*`，补齐 `.0.` 避免与 `21.1.*` 等小版本串号。
    let expected_prefix = if let Some(stripped) = trimmed.strip_prefix("1.") {
        if stripped.contains('.') {
            format!("{stripped}.")
        } else {
            format!("{stripped}.0.")
        }
    } else {
        format!("{trimmed}.")
    };
    neoforge_version.starts_with(&expected_prefix)
}

#[async_trait]
impl ModLoader for NeoForgeLoader {
    fn kind(&self) -> LoaderKind {
        LoaderKind::NeoForge
    }

    async fn list_versions(
        &self,
        mc_version: &str,
        cancel: CancellationToken,
    ) -> DmcResult<Vec<LoaderVersion>> {
        let all = self.fetch_all_versions(&cancel).await?;
        Ok(filter_neoforge_versions(&all, mc_version))
    }

    async fn install_profile(
        &self,
        req: &LoaderInstallRequest,
        cancel: CancellationToken,
    ) -> DmcResult<LoaderProfilePatch> {
        if cancel.is_cancelled() {
            return Err(DmcError::cancelled("NeoForge install_profile cancelled"));
        }
        validate_version_segment(&req.mc_version)?;
        validate_version_segment(&req.loader_version)?;

        let base = self.maven_base_url.trim_end_matches('/');
        let ver = &req.loader_version;

        // 先探测可选的远端预展开 `profile.json`；若是用户主动取消必须显式向上返回，绝不能被回退分支吞掉。
        let profile_url = format!("{base}/net/neoforged/neoforge/{ver}/profile.json");
        let profile = match fetch_text_cancellable(&self.client, &profile_url, &cancel).await {
            Ok(body) => serde_json::from_str::<StandardProfileJson>(&body).ok(),
            Err(err) if err.code == ErrorCode::Cancelled => return Err(err),
            Err(_) => None,
        };
        build_profile(req, profile)
    }
}

fn build_profile(
    req: &LoaderInstallRequest,
    profile: Option<StandardProfileJson>,
) -> DmcResult<LoaderProfilePatch> {
    let ver = &req.loader_version;
    if let Some(profile) = profile {
        let mut libs = Vec::with_capacity(profile.libraries.len());
        for lib in profile.libraries {
            let lib_rel = maven_coord_to_rel_path(&lib.name)?;
            let maven_root = lib
                .url
                .as_deref()
                .filter(|url| !url.is_empty())
                .unwrap_or(NEOFORGE_MAVEN_BASE_URL)
                .trim_end_matches('/');
            let url = canonical_maven_url(
                &format!("{maven_root}/{lib_rel}"),
                NEOFORGE_MAVEN_BASE_URL,
                &lib_rel,
            );
            libs.push(LoaderLibrary {
                name: lib.name,
                path: req.pool_dir.join("libraries").join(&lib_rel),
                url: Some(url),
                sha1: lib.sha1,
                size: lib.size,
            });
        }
        let (extra_jvm_args, extra_game_args) = match profile.arguments {
            Some(args) => (args.jvm, args.game),
            None => (Vec::new(), Vec::new()),
        };
        return Ok(LoaderProfilePatch {
            loader: LoaderKind::NeoForge,
            loader_version: ver.clone(),
            main_class: profile.main_class,
            libraries: libs,
            extra_jvm_args,
            extra_game_args,
            recommended_companion_mods: Vec::new(),
        });
    }

    let coord = format!("net.neoforged:neoforge:{ver}:installer");
    let rel = maven_coord_to_rel_path(&coord)?;
    let installer_url = format!("{NEOFORGE_MAVEN_BASE_URL}/{rel}");
    let installer_path: PathBuf = req.pool_dir.join("libraries").join(&rel);

    // 无预展开 `profile.json` 时，回退为指向官方 installer JAR 的标准 `BootstrapLauncher` 补丁。
    Ok(LoaderProfilePatch {
        loader: LoaderKind::NeoForge,
        loader_version: ver.clone(),
        main_class: "cpw.mods.bootstraplauncher.BootstrapLauncher".to_string(),
        libraries: vec![LoaderLibrary {
            name: coord,
            path: installer_path,
            url: Some(installer_url),
            sha1: None,
            size: None,
        }],
        extra_jvm_args: vec![
            "-Djava.net.preferIPv6Addresses=system".to_string(),
            format!(
                "-DlibraryDirectory={}",
                req.pool_dir.join("libraries").display()
            ),
        ],
        extra_game_args: vec![
            "--launchTarget".to_string(),
            "forgeclient".to_string(),
            "--fml.neoForgeVersion".to_string(),
            ver.clone(),
            "--fml.mcVersion".to_string(),
            req.mc_version.clone(),
        ],
        recommended_companion_mods: Vec::new(),
    })
}

#[cfg(test)]
#[path = "neoforge_tests.rs"]
mod tests;
