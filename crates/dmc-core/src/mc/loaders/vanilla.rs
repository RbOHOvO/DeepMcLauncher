//! 原版 Minecraft (`VanillaLoader`) 官方版本清单拉取与启动配置生成。
//! Official Mojang Vanilla loader reading `version_manifest_v2.json` and `<mc_version>.json`.

use async_trait::async_trait;
use tokio_util::sync::CancellationToken;

use super::{default_http_client, fetch_text_cancellable};
use crate::error::{DmcError, DmcResult};
use crate::mc::manifest::{
    maven_coord_to_rel_path, VersionJson, VersionManifestV2, MOJANG_VERSION_MANIFEST_V2_URL,
};
use crate::traits::ModLoader;
use crate::types::{
    LoaderInstallRequest, LoaderKind, LoaderLibrary, LoaderProfilePatch, LoaderVersion,
};

/// Official Mojang Vanilla loader reading `version_manifest_v2.json`.
#[derive(Debug, Clone)]
pub struct VanillaLoader {
    client: reqwest::Client,
    manifest_url: String,
}

impl VanillaLoader {
    pub fn new() -> Self {
        Self {
            client: default_http_client(),
            manifest_url: MOJANG_VERSION_MANIFEST_V2_URL.to_string(),
        }
    }

    pub fn with_manifest_url(client: reqwest::Client, manifest_url: impl Into<String>) -> Self {
        Self {
            client,
            manifest_url: manifest_url.into(),
        }
    }

    pub async fn fetch_manifest(&self, cancel: &CancellationToken) -> DmcResult<VersionManifestV2> {
        let body = fetch_text_cancellable(&self.client, &self.manifest_url, cancel).await?;
        serde_json::from_str(&body).map_err(DmcError::from)
    }

    pub async fn fetch_version_json(
        &self,
        mc_version: &str,
        cancel: &CancellationToken,
    ) -> DmcResult<VersionJson> {
        let manifest = self.fetch_manifest(cancel).await?;
        let entry = manifest.find_version(mc_version).ok_or_else(|| {
            DmcError::not_found(format!(
                "Minecraft version '{mc_version}' not found in Mojang manifest"
            ))
        })?;
        let body = fetch_text_cancellable(&self.client, &entry.url, cancel).await?;
        serde_json::from_str(&body).map_err(DmcError::from)
    }
}

impl Default for VanillaLoader {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl ModLoader for VanillaLoader {
    fn kind(&self) -> LoaderKind {
        LoaderKind::Vanilla
    }

    async fn list_versions(
        &self,
        mc_version: &str,
        cancel: CancellationToken,
    ) -> DmcResult<Vec<LoaderVersion>> {
        let manifest = self.fetch_manifest(&cancel).await?;
        let mut versions = Vec::new();
        for entry in manifest.versions {
            if !mc_version.is_empty() && entry.id != mc_version {
                continue;
            }
            versions.push(LoaderVersion {
                version: entry.id.clone(),
                mc_version: entry.id,
                stable: entry.version_type == "release",
                released_at: Some(entry.release_time),
            });
        }
        Ok(versions)
    }

    async fn install_profile(
        &self,
        req: &LoaderInstallRequest,
        cancel: CancellationToken,
    ) -> DmcResult<LoaderProfilePatch> {
        let version = self.fetch_version_json(&req.mc_version, &cancel).await?;
        let mut libraries = Vec::new();
        for lib in &version.libraries {
            if let Some(artifact) = lib.downloads.as_ref().and_then(|d| d.artifact.as_ref()) {
                let rel = match &artifact.path {
                    Some(p) if !p.is_empty() => p.clone(),
                    _ => maven_coord_to_rel_path(&lib.name)?,
                };
                libraries.push(LoaderLibrary {
                    name: lib.name.clone(),
                    path: req.pool_dir.join("libraries").join(rel),
                    url: Some(artifact.url.clone()),
                    sha1: Some(artifact.sha1.clone()),
                    size: Some(artifact.size),
                });
            }
        }

        Ok(LoaderProfilePatch {
            loader: LoaderKind::Vanilla,
            loader_version: version.id,
            main_class: version.main_class,
            libraries,
            extra_jvm_args: Vec::new(),
            extra_game_args: Vec::new(),
            recommended_companion_mods: Vec::new(),
        })
    }
}
