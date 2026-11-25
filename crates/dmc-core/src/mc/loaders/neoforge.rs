//! NeoForge 模组加载器 (`NeoForgeLoader`)：Maven `maven-metadata.xml` 解析、两段/三段 MC 版本前缀匹配与引导配置。
//! NeoForge mod loader backed by NeoForge Maven metadata and BootstrapLauncher profile generation.

use std::path::PathBuf;

use async_trait::async_trait;
use tokio_util::sync::CancellationToken;

use super::{default_http_client, fetch_text_cancellable, StandardProfileJson};
use crate::error::{DmcError, DmcResult, ErrorCode};
use crate::mc::manifest::maven_coord_to_rel_path;
use crate::net::NetClient;
use crate::traits::ModLoader;
use crate::types::{
    LoaderInstallRequest, LoaderKind, LoaderLibrary, LoaderProfilePatch, LoaderVersion,
};

pub const NEOFORGE_MAVEN_BASE_URL: &str = "https://maven.neoforged.net/releases";

/// NeoForge mod loader backed by NeoForge Maven metadata.
#[derive(Debug, Clone)]
pub struct NeoForgeLoader {
    client: reqwest::Client,
    maven_base_url: String,
}

impl NeoForgeLoader {
    pub fn new() -> Self {
        Self {
            client: default_http_client(),
            maven_base_url: NEOFORGE_MAVEN_BASE_URL.to_string(),
        }
    }

    pub fn from_net_client(net_client: &NetClient) -> Self {
        Self {
            client: net_client.http().clone(),
            maven_base_url: NEOFORGE_MAVEN_BASE_URL.to_string(),
        }
    }

    pub fn with_base_url(client: reqwest::Client, maven_base_url: impl Into<String>) -> Self {
        Self {
            client,
            maven_base_url: maven_base_url.into(),
        }
    }
}

impl Default for NeoForgeLoader {
    fn default() -> Self {
        Self::new()
    }
}

/// Parses `<version>...</version>` entries from Maven `maven-metadata.xml`.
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

/// Maps Minecraft version to NeoForge version prefix:
/// - `1.21` (2-segment `1.X`) -> `21.0.` (never falsely matching `21.1.x` or `21.4.x`)
/// - `1.21.1` (3-segment `1.X.Y`) -> `21.1.`
/// - `26.1` (year-numbered release) -> `26.1.`
pub fn neoforge_matches_mc_version(neoforge_version: &str, mc_version: &str) -> bool {
    let trimmed = mc_version.trim();
    if trimmed.is_empty() {
        return true;
    }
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
        let base = self.maven_base_url.trim_end_matches('/');
        let url = format!("{base}/net/neoforged/neoforge/maven-metadata.xml");
        let xml = fetch_text_cancellable(&self.client, &url, &cancel).await?;

        let mut list: Vec<LoaderVersion> = parse_maven_metadata_versions(&xml)
            .into_iter()
            .filter(|ver| neoforge_matches_mc_version(ver, mc_version))
            .map(|ver| {
                let lower = ver.to_ascii_lowercase();
                let stable = !lower.contains("beta") && !lower.contains("alpha");
                LoaderVersion {
                    version: ver,
                    mc_version: mc_version.to_string(),
                    stable,
                    released_at: None,
                }
            })
            .collect();
        // Present newest versions first.
        list.reverse();
        Ok(list)
    }

    async fn install_profile(
        &self,
        req: &LoaderInstallRequest,
        cancel: CancellationToken,
    ) -> DmcResult<LoaderProfilePatch> {
        if cancel.is_cancelled() {
            return Err(DmcError::cancelled("NeoForge install_profile cancelled"));
        }

        let base = self.maven_base_url.trim_end_matches('/');
        let ver = &req.loader_version;
        let coord = format!("net.neoforged:neoforge:{ver}:installer");
        let rel = maven_coord_to_rel_path(&coord)?;
        let installer_url = format!("{base}/{rel}");
        let installer_path: PathBuf = req.pool_dir.join("libraries").join(&rel);

        // Optional remote profile JSON check (propagating `ErrorCode::Cancelled` explicitly).
        let profile_url = format!("{base}/net/neoforged/neoforge/{ver}/profile.json");
        match fetch_text_cancellable(&self.client, &profile_url, &cancel).await {
            Ok(body) => {
                if let Ok(profile) = serde_json::from_str::<StandardProfileJson>(&body) {
                    let mut libs = Vec::with_capacity(profile.libraries.len());
                    for lib in profile.libraries {
                        let lib_rel = maven_coord_to_rel_path(&lib.name)?;
                        let maven_root = lib.url.as_deref().unwrap_or(base).trim_end_matches('/');
                        libs.push(LoaderLibrary {
                            name: lib.name,
                            path: req.pool_dir.join("libraries").join(&lib_rel),
                            url: Some(format!("{maven_root}/{lib_rel}")),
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
            }
            Err(err) if err.code == ErrorCode::Cancelled => return Err(err),
            Err(_) => {}
        }

        // Standard NeoForge BootstrapLauncher profile referencing the installer artifact.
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
}
