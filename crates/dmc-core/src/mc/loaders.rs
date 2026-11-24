use std::path::PathBuf;

use async_trait::async_trait;
use serde::Deserialize;
use tokio_util::sync::CancellationToken;

use crate::error::{DmcError, DmcResult};
use crate::mc::manifest::{
    maven_coord_to_rel_path, VersionJson, VersionManifestV2, MOJANG_VERSION_MANIFEST_V2_URL,
};
use crate::traits::ModLoader;
use crate::types::{
    LoaderInstallRequest, LoaderKind, LoaderLibrary, LoaderProfilePatch, LoaderVersion,
};

pub const FABRIC_META_BASE_URL: &str = "https://meta.fabricmc.net";
pub const FABRIC_MAVEN_BASE_URL: &str = "https://maven.fabricmc.net";
pub const NEOFORGE_MAVEN_BASE_URL: &str = "https://maven.neoforged.net/releases";

fn default_http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent(format!("DeepMinecraft/{}", env!("CARGO_PKG_VERSION")))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

async fn fetch_text_cancellable(
    client: &reqwest::Client,
    url: &str,
    cancel: &CancellationToken,
) -> DmcResult<String> {
    let req_fut = async {
        let resp = client
            .get(url)
            .send()
            .await
            .map_err(|err| DmcError::network(format!("GET {url} failed: {err}")))?;
        if !resp.status().is_success() {
            return Err(DmcError::network(format!(
                "GET {url} returned HTTP {}",
                resp.status()
            )));
        }
        resp.text()
            .await
            .map_err(|err| DmcError::network(format!("reading response body from {url}: {err}")))
    };

    tokio::select! {
        _ = cancel.cancelled() => Err(DmcError::cancelled(format!("request cancelled: {url}"))),
        res = req_fut => res,
    }
}

// ── 1. VanillaLoader ─────────────────────────────────────────────────────────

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

// ── 2. FabricLoader ──────────────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
struct FabricLoaderListEntry {
    loader: FabricLoaderMeta,
}

#[derive(Debug, Deserialize)]
struct FabricLoaderMeta {
    version: String,
    #[serde(default)]
    stable: bool,
}

#[derive(Debug, Deserialize)]
struct FabricProfileJson {
    #[serde(rename = "mainClass")]
    main_class: String,
    #[serde(default)]
    arguments: Option<FabricProfileArgs>,
    #[serde(default)]
    libraries: Vec<FabricProfileLibrary>,
}

#[derive(Debug, Deserialize)]
struct FabricProfileArgs {
    #[serde(default)]
    jvm: Vec<String>,
    #[serde(default)]
    game: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct FabricProfileLibrary {
    name: String,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    sha1: Option<String>,
    #[serde(default)]
    size: Option<u64>,
}

/// Fabric mod loader backed by Fabric Meta API (`/v2/versions/loader/<mc>`).
#[derive(Debug, Clone)]
pub struct FabricLoader {
    client: reqwest::Client,
    meta_base_url: String,
    /// When `true`, attaches `"fabric-api"` to `recommended_companion_mods` for one-click install.
    pub include_fabric_api: bool,
}

impl FabricLoader {
    pub fn new() -> Self {
        Self {
            client: default_http_client(),
            meta_base_url: FABRIC_META_BASE_URL.to_string(),
            include_fabric_api: true,
        }
    }

    pub fn with_base_url(
        client: reqwest::Client,
        meta_base_url: impl Into<String>,
        include_fabric_api: bool,
    ) -> Self {
        Self {
            client,
            meta_base_url: meta_base_url.into(),
            include_fabric_api,
        }
    }
}

impl Default for FabricLoader {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl ModLoader for FabricLoader {
    fn kind(&self) -> LoaderKind {
        LoaderKind::Fabric
    }

    async fn list_versions(
        &self,
        mc_version: &str,
        cancel: CancellationToken,
    ) -> DmcResult<Vec<LoaderVersion>> {
        let base = self.meta_base_url.trim_end_matches('/');
        let url = format!("{base}/v2/versions/loader/{mc_version}");
        let body = fetch_text_cancellable(&self.client, &url, &cancel).await?;
        let entries: Vec<FabricLoaderListEntry> = serde_json::from_str(&body)?;

        Ok(entries
            .into_iter()
            .map(|e| LoaderVersion {
                version: e.loader.version,
                mc_version: mc_version.to_string(),
                stable: e.loader.stable,
                released_at: None,
            })
            .collect())
    }

    async fn install_profile(
        &self,
        req: &LoaderInstallRequest,
        cancel: CancellationToken,
    ) -> DmcResult<LoaderProfilePatch> {
        let base = self.meta_base_url.trim_end_matches('/');
        let url = format!(
            "{base}/v2/versions/loader/{}/{}/profile/json",
            req.mc_version, req.loader_version
        );
        let body = fetch_text_cancellable(&self.client, &url, &cancel).await?;
        let profile: FabricProfileJson = serde_json::from_str(&body)?;

        let mut libraries = Vec::with_capacity(profile.libraries.len());
        for lib in profile.libraries {
            let rel = maven_coord_to_rel_path(&lib.name)?;
            let maven_base = lib
                .url
                .as_deref()
                .unwrap_or(FABRIC_MAVEN_BASE_URL)
                .trim_end_matches('/');
            libraries.push(LoaderLibrary {
                name: lib.name,
                path: req.pool_dir.join("libraries").join(&rel),
                url: Some(format!("{maven_base}/{rel}")),
                sha1: lib.sha1,
                size: lib.size,
            });
        }

        let (extra_jvm_args, extra_game_args) = match profile.arguments {
            Some(args) => (args.jvm, args.game),
            None => (Vec::new(), Vec::new()),
        };

        let recommended_companion_mods = if self.include_fabric_api {
            vec!["fabric-api".to_string()]
        } else {
            Vec::new()
        };

        Ok(LoaderProfilePatch {
            loader: LoaderKind::Fabric,
            loader_version: req.loader_version.clone(),
            main_class: profile.main_class,
            libraries,
            extra_jvm_args,
            extra_game_args,
            recommended_companion_mods,
        })
    }
}

// ── 3. NeoForgeLoader ────────────────────────────────────────────────────────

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

/// Maps Minecraft version to NeoForge version prefix (e.g. `1.21.1` -> `21.1.`, `26.1` -> `26.1.`).
pub fn neoforge_matches_mc_version(neoforge_version: &str, mc_version: &str) -> bool {
    if mc_version.is_empty() {
        return true;
    }
    let expected_prefix = if let Some(stripped) = mc_version.strip_prefix("1.") {
        format!("{stripped}.")
    } else {
        format!("{mc_version}.")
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

        // Optional remote profile JSON check (allows mock or pre-extracted mirror profile).
        let profile_url = format!("{base}/net/neoforged/neoforge/{ver}/profile.json");
        if let Ok(body) = fetch_text_cancellable(&self.client, &profile_url, &cancel).await {
            if let Ok(profile) = serde_json::from_str::<FabricProfileJson>(&body) {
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

#[cfg(test)]
mod tests {
    use axum::{routing::get, Router};
    use tokio::net::TcpListener;

    use super::*;

    async fn spawn_mock_server(router: Router) -> String {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock listener");
        let addr = listener.local_addr().expect("local addr");
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn fabric_loader_parses_mock_meta_and_attaches_fabric_api_hint() {
        let router = Router::new()
            .route(
                "/v2/versions/loader/1.21.1",
                get(|| async {
                    r#"[
                        { "loader": { "version": "0.16.10", "stable": true } },
                        { "loader": { "version": "0.16.9-beta", "stable": false } }
                    ]"#
                }),
            )
            .route(
                "/v2/versions/loader/1.21.1/0.16.10/profile/json",
                get(|| async {
                    r#"{
                        "id": "fabric-loader-0.16.10-1.21.1",
                        "mainClass": "net.fabricmc.loader.impl.launch.knot.KnotClient",
                        "arguments": {
                            "jvm": ["-DFabricMcEmu=net.minecraft.client.main.Main"],
                            "game": []
                        },
                        "libraries": [
                            {
                                "name": "net.fabricmc:fabric-loader:0.16.10",
                                "url": "https://maven.fabricmc.net/",
                                "sha1": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                                "size": 12345
                            }
                        ]
                    }"#
                }),
            );

        let base = spawn_mock_server(router).await;
        let loader = FabricLoader::with_base_url(default_http_client(), base, true);
        let cancel = CancellationToken::new();

        let versions = loader
            .list_versions("1.21.1", cancel.clone())
            .await
            .expect("list fabric versions");
        assert_eq!(versions.len(), 2);
        assert_eq!(versions[0].version, "0.16.10");
        assert!(versions[0].stable);

        let patch = loader
            .install_profile(
                &LoaderInstallRequest {
                    mc_version: "1.21.1".to_string(),
                    loader_version: "0.16.10".to_string(),
                    pool_dir: PathBuf::from("/tmp/pool"),
                    java_path: None,
                },
                cancel,
            )
            .await
            .expect("install fabric profile");
        assert_eq!(
            patch.main_class,
            "net.fabricmc.loader.impl.launch.knot.KnotClient"
        );
        assert_eq!(patch.libraries.len(), 1);
        assert!(patch.libraries[0]
            .url
            .as_deref()
            .unwrap_or_default()
            .ends_with("net/fabricmc/fabric-loader/0.16.10/fabric-loader-0.16.10.jar"));
        assert_eq!(patch.recommended_companion_mods, vec!["fabric-api"]);
    }

    #[tokio::test]
    async fn neoforge_loader_parses_maven_metadata_and_builds_profile() {
        let router = Router::new().route(
            "/net/neoforged/neoforge/maven-metadata.xml",
            get(|| async {
                r#"<metadata>
                    <versioning>
                        <versions>
                            <version>20.4.237</version>
                            <version>21.1.72-beta</version>
                            <version>21.1.90</version>
                            <version>26.1.0</version>
                        </versions>
                    </versioning>
                </metadata>"#
            }),
        );

        let base = spawn_mock_server(router).await;
        let loader = NeoForgeLoader::with_base_url(default_http_client(), base);
        let cancel = CancellationToken::new();

        let v121 = loader
            .list_versions("1.21.1", cancel.clone())
            .await
            .expect("list neoforge 1.21.1");
        assert_eq!(v121.len(), 2);
        assert_eq!(v121[0].version, "21.1.90");
        assert!(v121[0].stable);
        assert_eq!(v121[1].version, "21.1.72-beta");
        assert!(!v121[1].stable);

        let v26 = loader
            .list_versions("26.1", cancel.clone())
            .await
            .expect("list neoforge 26.1");
        assert_eq!(v26.len(), 1);
        assert_eq!(v26[0].version, "26.1.0");

        let patch = loader
            .install_profile(
                &LoaderInstallRequest {
                    mc_version: "1.21.1".to_string(),
                    loader_version: "21.1.90".to_string(),
                    pool_dir: PathBuf::from("/tmp/pool"),
                    java_path: None,
                },
                cancel,
            )
            .await
            .expect("neoforge profile");
        assert_eq!(
            patch.main_class,
            "cpw.mods.bootstraplauncher.BootstrapLauncher"
        );
        assert!(patch.extra_game_args.contains(&"21.1.90".to_string()));
    }

    #[tokio::test]
    async fn vanilla_loader_fetches_mock_manifest_and_version_json() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind local port");
        let addr = listener.local_addr().expect("local addr");
        let base = format!("http://{addr}");
        let version_url = format!("{base}/versions/26.1.json");
        let manifest_body = format!(
            r#"{{
                "latest": {{ "release": "26.1", "snapshot": "26.1" }},
                "versions": [
                    {{
                        "id": "26.1",
                        "type": "release",
                        "url": "{version_url}",
                        "time": "2026-06-01T00:00:00Z",
                        "releaseTime": "2026-06-01T00:00:00Z"
                    }}
                ]
            }}"#
        );
        let router = Router::new()
            .route(
                "/mc/game/version_manifest_v2.json",
                get(move || {
                    let body = manifest_body.clone();
                    async move { body }
                }),
            )
            .route(
                "/versions/26.1.json",
                get(|| async {
                    r#"{
                        "id": "26.1",
                        "mainClass": "net.minecraft.client.main.Main",
                        "assets": "26",
                        "javaVersion": { "component": "java-runtime-epsilon", "majorVersion": 25 }
                    }"#
                }),
            );
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let loader = VanillaLoader::with_manifest_url(
            default_http_client(),
            format!("{base}/mc/game/version_manifest_v2.json"),
        );
        let cancel = CancellationToken::new();

        let versions = loader
            .list_versions("26.1", cancel.clone())
            .await
            .expect("list vanilla versions");
        assert_eq!(versions.len(), 1);
        assert_eq!(versions[0].version, "26.1");
        assert!(versions[0].stable);

        let version_json = loader
            .fetch_version_json("26.1", &cancel)
            .await
            .expect("fetch 26.1 version json");
        assert_eq!(version_json.required_java_major(), 25);
        assert_eq!(version_json.java_component(), Some("java-runtime-epsilon"));

        let patch = loader
            .install_profile(
                &LoaderInstallRequest {
                    mc_version: "26.1".to_string(),
                    loader_version: "26.1".to_string(),
                    pool_dir: PathBuf::from("/tmp/pool"),
                    java_path: None,
                },
                cancel,
            )
            .await
            .expect("install vanilla profile");
        assert_eq!(patch.main_class, "net.minecraft.client.main.Main");
    }
}
