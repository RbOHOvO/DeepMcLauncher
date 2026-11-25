//! `<DataRoot>/pool/` 全局共享只读公共池路径定位与游戏启动前快速文件完整性自检。
//! Global shared read-only asset/library/version pool and pre-launch integrity verification.

use std::collections::BTreeSet;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use sha1::{Digest as _, Sha1};

use crate::error::DmcResult;
use crate::mc::manifest::{
    maven_coord_to_rel_path, AssetIndexJson, RuleContext, VersionJson, MOJANG_LIBRARIES_BASE_URL,
    MOJANG_RESOURCES_BASE_URL,
};
use crate::types::{AssetKind, DownloadItem, HashSpec, LoaderLibrary};

/// Shared read-only asset/library/version/runtime pool under `<DataRoot>/pool/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedPool {
    pool_root: PathBuf,
}

impl SharedPool {
    pub fn from_data_root(data_root: &Path) -> Self {
        Self {
            pool_root: data_root.join("pool"),
        }
    }

    pub fn from_pool_root(pool_root: PathBuf) -> Self {
        Self { pool_root }
    }

    pub fn pool_root(&self) -> &Path {
        &self.pool_root
    }

    pub fn assets_dir(&self) -> PathBuf {
        self.pool_root.join("assets")
    }

    pub fn asset_indexes_dir(&self) -> PathBuf {
        self.assets_dir().join("indexes")
    }

    pub fn asset_index_path(&self, index_id: &str) -> PathBuf {
        self.asset_indexes_dir().join(format!("{index_id}.json"))
    }

    pub fn asset_object_path(&self, sha1_hash: &str) -> PathBuf {
        let prefix = sha1_hash.get(0..2).unwrap_or("00");
        self.assets_dir()
            .join("objects")
            .join(prefix)
            .join(sha1_hash)
    }

    pub fn libraries_dir(&self) -> PathBuf {
        self.pool_root.join("libraries")
    }

    pub fn library_path(&self, rel_path: &str) -> PathBuf {
        self.libraries_dir().join(rel_path)
    }

    pub fn versions_dir(&self) -> PathBuf {
        self.pool_root.join("versions")
    }

    pub fn client_jar_path(&self, version_id: &str) -> PathBuf {
        self.versions_dir()
            .join(version_id)
            .join(format!("{version_id}.jar"))
    }

    pub fn version_json_path(&self, version_id: &str) -> PathBuf {
        self.versions_dir()
            .join(version_id)
            .join(format!("{version_id}.json"))
    }

    pub fn runtimes_dir(&self) -> PathBuf {
        self.pool_root.join("runtimes")
    }

    pub fn tools_dir(&self) -> PathBuf {
        self.pool_root.join("tools")
    }

    /// Pre-launch rapid integrity check: compares local files against expected existence,
    /// file size, and optional SHA-1 hash, returning missing/corrupted `DownloadItem`s.
    pub fn collect_missing_files(
        &self,
        version: &VersionJson,
        extra_libraries: &[LoaderLibrary],
        asset_index: Option<&AssetIndexJson>,
        rule_ctx: &RuleContext,
        verify_hashes: bool,
    ) -> DmcResult<Vec<DownloadItem>> {
        let mut missing = Vec::new();
        let mut seen_dests: BTreeSet<PathBuf> = BTreeSet::new();

        let mut push_if_missing = |item: DownloadItem| {
            if !seen_dests.insert(item.dest_path.clone()) {
                return;
            }
            let expected_sha1 = match &item.hash {
                Some(HashSpec::Sha1(h)) => Some(h.as_str()),
                _ => None,
            };
            if !verify_file_integrity(
                &item.dest_path,
                item.expected_size,
                expected_sha1,
                verify_hashes,
            ) {
                missing.push(item);
            }
        };

        // 1. Client JAR.
        if let Some(client) = version.downloads.as_ref().and_then(|d| d.client.as_ref()) {
            push_if_missing(DownloadItem {
                url: client.url.clone(),
                asset_kind: AssetKind::ClientJar,
                dest_path: self.client_jar_path(&version.id),
                hash: Some(HashSpec::Sha1(client.sha1.clone())),
                expected_size: Some(client.size),
                allow_mirrors: true,
            });
        }

        // 2. Mojang rule-filtered libraries + OS native classifiers.
        for lib in version.active_libraries(rule_ctx) {
            if let Some(artifact) = lib.downloads.as_ref().and_then(|d| d.artifact.as_ref()) {
                let rel = match &artifact.path {
                    Some(p) if !p.is_empty() => p.clone(),
                    _ => maven_coord_to_rel_path(&lib.name)?,
                };
                push_if_missing(DownloadItem {
                    url: artifact.url.clone(),
                    asset_kind: AssetKind::Library,
                    dest_path: self.library_path(&rel),
                    hash: Some(HashSpec::Sha1(artifact.sha1.clone())),
                    expected_size: Some(artifact.size),
                    allow_mirrors: true,
                });
            } else if let Some(base_url) = &lib.url {
                let rel = maven_coord_to_rel_path(&lib.name)?;
                let trimmed = base_url.trim_end_matches('/');
                push_if_missing(DownloadItem {
                    url: format!("{trimmed}/{rel}"),
                    asset_kind: AssetKind::Library,
                    dest_path: self.library_path(&rel),
                    hash: None,
                    expected_size: None,
                    allow_mirrors: true,
                });
            } else {
                let rel = maven_coord_to_rel_path(&lib.name)?;
                push_if_missing(DownloadItem {
                    url: format!("{MOJANG_LIBRARIES_BASE_URL}/{rel}"),
                    asset_kind: AssetKind::Library,
                    dest_path: self.library_path(&rel),
                    hash: None,
                    expected_size: None,
                    allow_mirrors: true,
                });
            }

            if let Some(native) = VersionJson::resolve_native_artifact(
                lib,
                rule_ctx.platform.os,
                rule_ctx.platform.arch,
            ) {
                let rel = match &native.path {
                    Some(p) if !p.is_empty() => p.clone(),
                    _ => maven_coord_to_rel_path(&lib.name)?,
                };
                push_if_missing(DownloadItem {
                    url: native.url.clone(),
                    asset_kind: AssetKind::Library,
                    dest_path: self.library_path(&rel),
                    hash: Some(HashSpec::Sha1(native.sha1.clone())),
                    expected_size: Some(native.size),
                    allow_mirrors: true,
                });
            }
        }

        // 3. ModLoader extra libraries (Fabric / NeoForge / Forge / Quilt).
        for lib in extra_libraries {
            if let Some(ref url) = lib.url {
                let dest = if lib.path.is_absolute() {
                    lib.path.clone()
                } else {
                    self.libraries_dir().join(&lib.path)
                };
                push_if_missing(DownloadItem {
                    url: url.clone(),
                    asset_kind: AssetKind::Library,
                    dest_path: dest,
                    hash: lib.sha1.clone().map(HashSpec::Sha1),
                    expected_size: lib.size,
                    allow_mirrors: true,
                });
            }
        }

        // 4. Asset index JSON itself.
        if let Some(ref idx_ref) = version.asset_index {
            push_if_missing(DownloadItem {
                url: idx_ref.url.clone(),
                asset_kind: AssetKind::Manifest,
                dest_path: self.asset_index_path(&idx_ref.id),
                hash: Some(HashSpec::Sha1(idx_ref.sha1.clone())),
                expected_size: Some(idx_ref.size),
                allow_mirrors: true,
            });
        }

        // 5. Asset objects inside the resolved asset index.
        if let Some(index) = asset_index {
            for obj in index.objects.values() {
                let prefix = obj.hash.get(0..2).unwrap_or("00");
                push_if_missing(DownloadItem {
                    url: format!("{MOJANG_RESOURCES_BASE_URL}/{prefix}/{}", obj.hash),
                    asset_kind: AssetKind::Asset,
                    dest_path: self.asset_object_path(&obj.hash),
                    hash: Some(HashSpec::Sha1(obj.hash.clone())),
                    expected_size: Some(obj.size),
                    allow_mirrors: true,
                });
            }
        }

        Ok(missing)
    }
}

/// Checks whether a local pool file exists, matches `expected_size`, and optionally matches `expected_sha1`.
pub fn verify_file_integrity(
    path: &Path,
    expected_size: Option<u64>,
    expected_sha1: Option<&str>,
    verify_hash: bool,
) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    if let Some(size) = expected_size {
        if meta.len() != size {
            return false;
        }
    }
    if verify_hash {
        if let Some(sha1_expected) = expected_sha1 {
            match compute_file_sha1(path) {
                Ok(actual) => {
                    if !actual.eq_ignore_ascii_case(sha1_expected) {
                        return false;
                    }
                }
                Err(_) => return false,
            }
        }
    }
    true
}

pub fn compute_file_sha1(path: &Path) -> DmcResult<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha1::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}
