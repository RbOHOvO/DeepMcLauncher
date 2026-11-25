//! `<DataRoot>/pool/` 全局共享只读公共池路径定位与游戏启动前并发文件完整性自检。
//! Global shared read-only asset/library/version pool and pre-launch integrity verification.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::error::{DmcError, DmcResult};
use crate::mc::manifest::{
    maven_coord_to_rel_path, AssetIndexJson, RuleContext, VersionJson, MOJANG_LIBRARIES_BASE_URL,
    MOJANG_RESOURCES_BASE_URL,
};
use crate::net::downloader::verify::compute_file_sha1_sync;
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

    /// Async wrapper running [`Self::collect_missing_files`] inside `tokio::task::spawn_blocking`
    /// so checking 3,500+ asset files never blocks Tokio async runtime threads.
    pub async fn collect_missing_files_async(
        &self,
        version: VersionJson,
        extra_libraries: Vec<LoaderLibrary>,
        asset_index: Option<AssetIndexJson>,
        rule_ctx: RuleContext,
        verify_hashes: bool,
    ) -> DmcResult<Vec<DownloadItem>> {
        let pool = self.clone();
        tokio::task::spawn_blocking(move || {
            pool.collect_missing_files(
                &version,
                &extra_libraries,
                asset_index.as_ref(),
                &rule_ctx,
                verify_hashes,
            )
        })
        .await
        .map_err(|err| DmcError::internal(format!("pool integrity check panicked: {err}")))?
    }

    /// Pre-launch integrity check: defaults to fast existence + size checks (`verify_hashes = false`),
    /// and uses bounded parallel worker threads when `verify_hashes = true` on large batches.
    pub fn collect_missing_files(
        &self,
        version: &VersionJson,
        extra_libraries: &[LoaderLibrary],
        asset_index: Option<&AssetIndexJson>,
        rule_ctx: &RuleContext,
        verify_hashes: bool,
    ) -> DmcResult<Vec<DownloadItem>> {
        let candidates =
            self.enumerate_expected_files(version, extra_libraries, asset_index, rule_ctx)?;

        if verify_hashes && candidates.len() >= 16 {
            let worker_count = std::thread::available_parallelism()
                .map(|n| n.get().clamp(2, 8))
                .unwrap_or(4)
                .min(candidates.len());
            let mut flags = vec![false; candidates.len()];
            let cursor = AtomicUsize::new(0);

            // Partition deterministically via index cursor without cloning `DownloadItem`s.
            let results: Vec<bool> = std::thread::scope(|s| {
                let items_ref = &candidates;
                let cursor_ref = &cursor;
                let mut handles = Vec::with_capacity(worker_count);
                for _ in 0..worker_count {
                    handles.push(s.spawn(move || {
                        let mut local = Vec::new();
                        loop {
                            let idx = cursor_ref.fetch_add(1, Ordering::Relaxed);
                            if idx >= items_ref.len() {
                                break;
                            }
                            let item = &items_ref[idx];
                            let expected_sha1 = match &item.hash {
                                Some(HashSpec::Sha1(h)) => Some(h.as_str()),
                                _ => None,
                            };
                            let ok = verify_file_integrity(
                                &item.dest_path,
                                item.expected_size,
                                expected_sha1,
                                true,
                            );
                            local.push((idx, ok));
                        }
                        local
                    }));
                }
                for h in handles {
                    if let Ok(pairs) = h.join() {
                        for (idx, ok) in pairs {
                            flags[idx] = ok;
                        }
                    }
                }
                flags
            });

            return Ok(candidates
                .into_iter()
                .zip(results)
                .filter_map(|(item, ok)| (!ok).then_some(item))
                .collect());
        }

        Ok(candidates
            .into_iter()
            .filter(|item| {
                let expected_sha1 = match &item.hash {
                    Some(HashSpec::Sha1(h)) => Some(h.as_str()),
                    _ => None,
                };
                !verify_file_integrity(
                    &item.dest_path,
                    item.expected_size,
                    expected_sha1,
                    verify_hashes,
                )
            })
            .collect())
    }

    fn enumerate_expected_files(
        &self,
        version: &VersionJson,
        extra_libraries: &[LoaderLibrary],
        asset_index: Option<&AssetIndexJson>,
        rule_ctx: &RuleContext,
    ) -> DmcResult<Vec<DownloadItem>> {
        let mut items = Vec::new();
        let mut seen_dests: BTreeSet<PathBuf> = BTreeSet::new();
        let mut push_unique = |item: DownloadItem| {
            if seen_dests.insert(item.dest_path.clone()) {
                items.push(item);
            }
        };

        // 1. Client JAR.
        if let Some(client) = version.downloads.as_ref().and_then(|d| d.client.as_ref()) {
            push_unique(DownloadItem {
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
            match &lib.downloads {
                Some(downloads) => {
                    if let Some(ref artifact) = downloads.artifact {
                        let rel = match &artifact.path {
                            Some(p) if !p.is_empty() => p.clone(),
                            _ => maven_coord_to_rel_path(&lib.name)?,
                        };
                        push_unique(DownloadItem {
                            url: artifact.url.clone(),
                            asset_kind: AssetKind::Library,
                            dest_path: self.library_path(&rel),
                            hash: Some(HashSpec::Sha1(artifact.sha1.clone())),
                            expected_size: Some(artifact.size),
                            allow_mirrors: true,
                        });
                    } else if downloads.classifiers.is_empty() && lib.natives.is_empty() {
                        // Non-native entry with empty `downloads` object: fall back to Maven URL.
                        let rel = maven_coord_to_rel_path(&lib.name)?;
                        let base = lib
                            .url
                            .as_deref()
                            .unwrap_or(MOJANG_LIBRARIES_BASE_URL)
                            .trim_end_matches('/');
                        push_unique(DownloadItem {
                            url: format!("{base}/{rel}"),
                            asset_kind: AssetKind::Library,
                            dest_path: self.library_path(&rel),
                            hash: None,
                            expected_size: None,
                            allow_mirrors: true,
                        });
                    }
                }
                None => {
                    let rel = maven_coord_to_rel_path(&lib.name)?;
                    let base = lib
                        .url
                        .as_deref()
                        .unwrap_or(MOJANG_LIBRARIES_BASE_URL)
                        .trim_end_matches('/');
                    push_unique(DownloadItem {
                        url: format!("{base}/{rel}"),
                        asset_kind: AssetKind::Library,
                        dest_path: self.library_path(&rel),
                        hash: None,
                        expected_size: None,
                        allow_mirrors: true,
                    });
                }
            }

            if let Some((classifier, native)) = VersionJson::resolve_native_classifier_and_artifact(
                lib,
                rule_ctx.platform.os,
                rule_ctx.platform.arch,
            ) {
                let rel = match &native.path {
                    Some(p) if !p.is_empty() => p.clone(),
                    _ => maven_coord_to_rel_path(&format!("{}:{classifier}", lib.name))?,
                };
                push_unique(DownloadItem {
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
                push_unique(DownloadItem {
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
            push_unique(DownloadItem {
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
                push_unique(DownloadItem {
                    url: format!("{MOJANG_RESOURCES_BASE_URL}/{prefix}/{}", obj.hash),
                    asset_kind: AssetKind::Asset,
                    dest_path: self.asset_object_path(&obj.hash),
                    hash: Some(HashSpec::Sha1(obj.hash.clone())),
                    expected_size: Some(obj.size),
                    allow_mirrors: true,
                });
            }
        }

        Ok(items)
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
    compute_file_sha1_sync(path)
}
