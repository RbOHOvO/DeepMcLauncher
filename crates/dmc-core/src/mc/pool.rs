//! `<DataRoot>/pool/` 全局共享只读公共池路径定位与游戏启动前并发文件完整性自检。
//!
//! 所有实例共用一份客户端 JAR、依赖库、散列资源与 Java 运行时以节省磁盘空间；启动前快速扫描
//! 缺失或损坏项，必要时通过受控多线程并发核验 SHA-1，避免阻塞异步运行时。

use std::collections::BTreeSet;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

#[path = "pool_paths.rs"]
mod paths;

use paths::normalize_asset_hash;

use crate::error::{DmcError, DmcResult};
use crate::mc::manifest::{
    maven_coord_to_rel_path, AssetIndexJson, RuleContext, VersionJson, MOJANG_LIBRARIES_BASE_URL,
    MOJANG_RESOURCES_BASE_URL,
};
use crate::net::downloader::verify::compute_file_sha1_sync;
use crate::storage::dir_handle::BoundDir;
use crate::types::{AssetKind, DownloadItem, HashSpec, LoaderLibrary};

/// 位于 `<DataRoot>/pool/` 下的全局共享只读资源/依赖库/版本/运行时公共池。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedPool {
    pool_root: PathBuf,
}

impl SharedPool {
    /// 基于 `<DataRoot>` 构造公共池（自动拼接 `pool/` 子目录）。
    pub fn from_data_root(data_root: &Path) -> Self {
        Self {
            pool_root: data_root.join("pool"),
        }
    }

    /// 直接以指定 `pool/` 目录路径构造公共池实例。
    pub fn from_pool_root(pool_root: PathBuf) -> Self {
        Self { pool_root }
    }

    /// 返回公共池根目录 `<DataRoot>/pool/`。
    pub fn pool_root(&self) -> &Path {
        &self.pool_root
    }

    /// [`Self::collect_missing_files`] 的异步包装：放入 `spawn_blocking` 执行，避免扫描 3,500+ 资源卡死 Tokio 线程。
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

    /// 启动前公共池完整性自检，返回需补下的条目（默认仅核对存在性与大小实现秒开；`verify_hashes = true` 且数量 `>= 16` 时启多线程并发算 SHA-1）。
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
        let Ok(root) = BoundDir::open(&self.pool_root) else {
            return Ok(candidates);
        };
        let verify = |item: &DownloadItem| {
            let expected_sha1 = match &item.hash {
                Some(HashSpec::Sha1(hash)) => Some(hash.as_str()),
                _ => None,
            };
            let Ok(relative) = item.dest_path.strip_prefix(&self.pool_root) else {
                return false;
            };
            verify_pool_file(
                &root,
                relative,
                item.expected_size,
                expected_sha1,
                verify_hashes,
            )
        };

        if verify_hashes && candidates.len() >= 16 {
            let worker_count = std::thread::available_parallelism()
                .map(|n| n.get().clamp(2, 8))
                .unwrap_or(4)
                .min(candidates.len());
            let mut flags = vec![false; candidates.len()];
            let cursor = AtomicUsize::new(0);

            // 通过原子索引游标动态分片，避免多线程间克隆数千条 `DownloadItem`。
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
                            local.push((idx, verify(&items_ref[idx])));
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
            .filter(|item| !verify(item))
            .collect())
    }

    fn enumerate_expected_files(
        &self,
        version: &VersionJson,
        extra_libraries: &[LoaderLibrary],
        asset_index: Option<&AssetIndexJson>,
        rule_ctx: &RuleContext,
    ) -> DmcResult<Vec<DownloadItem>> {
        self.validate_version(version)?;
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
                dest_path: self.client_jar_path(&version.id)?,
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
                            Some(p) => p.clone(),
                            _ => maven_coord_to_rel_path(&lib.name)?,
                        };
                        push_unique(DownloadItem {
                            url: artifact.url.clone(),
                            asset_kind: AssetKind::Library,
                            dest_path: self.library_path(&rel)?,
                            hash: Some(HashSpec::Sha1(artifact.sha1.clone())),
                            expected_size: Some(artifact.size),
                            allow_mirrors: true,
                        });
                    } else if downloads.classifiers.is_empty() && lib.natives.is_empty() {
                        // 仅当既非原生库（无 `classifiers`/`natives`）又缺 `artifact` 时才回退拼 Maven 地址；
                        // 纯原生库条目在 Maven 上并不存在同名无后缀主 JAR，误拼会触发 404。
                        let rel = maven_coord_to_rel_path(&lib.name)?;
                        let base = lib
                            .url
                            .as_deref()
                            .unwrap_or(MOJANG_LIBRARIES_BASE_URL)
                            .trim_end_matches('/');
                        push_unique(DownloadItem {
                            url: format!("{base}/{rel}"),
                            asset_kind: AssetKind::Library,
                            dest_path: self.library_path(&rel)?,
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
                        dest_path: self.library_path(&rel)?,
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
                    Some(p) => p.clone(),
                    _ => maven_coord_to_rel_path(&format!("{}:{classifier}", lib.name))?,
                };
                push_unique(DownloadItem {
                    url: native.url.clone(),
                    asset_kind: AssetKind::Library,
                    dest_path: self.library_path(&rel)?,
                    hash: Some(HashSpec::Sha1(native.sha1.clone())),
                    expected_size: Some(native.size),
                    allow_mirrors: true,
                });
            }
        }

        // 3. ModLoader extra libraries (Fabric / NeoForge / Forge / Quilt).
        for lib in extra_libraries {
            let dest = self.loader_library_path(&lib.path)?;
            if let Some(ref url) = lib.url {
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
                dest_path: self.asset_index_path(&idx_ref.id)?,
                hash: Some(HashSpec::Sha1(idx_ref.sha1.clone())),
                expected_size: Some(idx_ref.size),
                allow_mirrors: true,
            });
        }

        // 5. Asset objects inside the resolved asset index.
        if let Some(index) = asset_index {
            for obj in index.objects.values() {
                let hash = normalize_asset_hash(&obj.hash)?;
                let prefix = &hash[..2];
                push_unique(DownloadItem {
                    url: format!("{MOJANG_RESOURCES_BASE_URL}/{prefix}/{hash}"),
                    asset_kind: AssetKind::Asset,
                    dest_path: self.asset_object_path(&hash)?,
                    hash: Some(HashSpec::Sha1(hash)),
                    expected_size: Some(obj.size),
                    allow_mirrors: true,
                });
            }
        }

        Ok(items)
    }
}

/// 校验单个公共池本地文件是否存在、字节大小一致，以及在 `verify_hash = true` 时 SHA-1 匹配。
pub fn verify_file_integrity(
    path: &Path,
    expected_size: Option<u64>,
    expected_sha1: Option<&str>,
    verify_hash: bool,
) -> bool {
    let Some((parent, filename)) = path.parent().zip(path.file_name()) else {
        return false;
    };
    let parent = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    BoundDir::open(parent).is_ok_and(|root| {
        verify_pool_file(
            &root,
            Path::new(filename),
            expected_size,
            expected_sha1,
            verify_hash,
        )
    })
}

/// 在已绑定的公共池根下逐段打开目标，并核验同一个普通文件句柄。
pub(super) fn verify_pool_file(
    root: &BoundDir,
    relative: &Path,
    expected_size: Option<u64>,
    expected_sha1: Option<&str>,
    verify_hash: bool,
) -> bool {
    let Ok(Some((file, len))) = root
        .target(relative, false)
        .and_then(|target| target.open())
    else {
        return false;
    };
    matches_integrity(file, len, expected_size, expected_sha1, verify_hash)
}

fn matches_integrity(
    mut file: File,
    len: u64,
    expected_size: Option<u64>,
    expected_sha1: Option<&str>,
    verify_hash: bool,
) -> bool {
    use sha1::{Digest, Sha1};

    if expected_size.is_some_and(|size| len != size) {
        return false;
    }
    if let Some(expected) = expected_sha1.filter(|_| verify_hash) {
        let mut sha = Sha1::new();
        return std::io::copy(&mut file, &mut sha).is_ok()
            && hex::encode(sha.finalize()).eq_ignore_ascii_case(expected);
    }
    true
}

/// 同步流式计算本地文件的小写十六进制 SHA-1 摘要。
pub fn compute_file_sha1(path: &Path) -> DmcResult<String> {
    compute_file_sha1_sync(path)
}
