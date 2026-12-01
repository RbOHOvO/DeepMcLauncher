//! `<DataRoot>/pool/` 全局共享只读公共池路径定位与游戏启动前并发文件完整性自检。
//!
//! 所有实例共用一份客户端 JAR、依赖库、散列资源与 Java 运行时以节省磁盘空间；启动前快速扫描
//! 缺失或损坏项，必要时通过受控多线程并发核验 SHA-1，避免阻塞异步运行时。

use std::collections::HashSet;
use std::fs::File;
use std::path::{Path, PathBuf};

#[path = "pool_paths.rs"]
mod paths;
#[path = "pool_scan.rs"]
mod scan;

use paths::normalize_asset_hash;
pub(crate) use paths::valid_segment;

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

    /// 精确相对于 `self.pool_root` 绑定受信任池根并逐段无跟随打开池内普通文件句柄与长度。
    pub(crate) fn open_pool_file(&self, path: &Path) -> Option<(File, u64)> {
        let rel = path.strip_prefix(&self.pool_root).ok()?;
        if rel.as_os_str().is_empty() {
            return None;
        }
        let root = BoundDir::open_trusted_root(&self.pool_root).ok()?;
        root.target(rel, false)
            .and_then(|t| t.open())
            .ok()
            .flatten()
    }

    /// 精确相对于 `self.pool_root` 核验池内本地文件大小与可选 SHA-1（兼容池外合法软链挂载祖先，严格拒绝池内任何软链替换）。
    pub fn verify_file(
        &self,
        path: &Path,
        expected_size: Option<u64>,
        expected_sha1: Option<&str>,
        verify_hash: bool,
    ) -> bool {
        let Some((file, len)) = self.open_pool_file(path) else {
            return false;
        };
        matches_integrity(file, len, expected_size, expected_sha1, verify_hash)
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

    /// 启动前公共池完整性自检，返回需补下的条目；至少 64 项的快速扫描或至少 16 项的 SHA-1 扫描使用有界并行。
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
        let Ok(root) = BoundDir::open_trusted_root(&self.pool_root) else {
            if let Some(index) = asset_index {
                self.validate_asset_index(index)?;
            }
            return Ok(candidates);
        };
        scan::collect(self, &root, candidates, verify_hashes)
    }

    fn enumerate_expected_files(
        &self,
        version: &VersionJson,
        extra_libraries: &[LoaderLibrary],
        asset_index: Option<&AssetIndexJson>,
        rule_ctx: &RuleContext,
    ) -> DmcResult<Vec<DownloadItem>> {
        self.validate_version(version)?;
        let library_capacity = 2 + version.libraries.len() + extra_libraries.len();
        let mut items =
            Vec::with_capacity(library_capacity + asset_index.map_or(0, |i| i.objects.len()));
        let mut seen_dests: HashSet<PathBuf> = HashSet::with_capacity(library_capacity);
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
            if let Some(artifact) = lib.downloads.as_ref().and_then(|d| d.artifact.as_ref()) {
                let dest_path = match &artifact.path {
                    Some(rel) => self.library_path(rel)?,
                    None => self.library_path(&maven_coord_to_rel_path(&lib.name)?)?,
                };
                push_unique(DownloadItem {
                    url: artifact.url.clone(),
                    asset_kind: AssetKind::Library,
                    dest_path,
                    hash: Some(HashSpec::Sha1(artifact.sha1.clone())),
                    expected_size: Some(artifact.size),
                    allow_mirrors: true,
                });
            } else if lib
                .downloads
                .as_ref()
                .is_none_or(|d| d.classifiers.is_empty() && lib.natives.is_empty())
            {
                // 纯原生库没有无后缀主 JAR，仅为其余旧版声明回退拼 Maven 地址。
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

        // 2b. macOS 上自动附带 JNA 5.14.0 兼容库，规避 JNA 5.8–5.12 dispatch.c:74 原生断言崩溃。
        for item in
            crate::mc::macos_jna::macos_jna_override_download_items(version, self, rule_ctx)?
        {
            push_unique(item);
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
            let objects_dir = self.assets_dir().join("objects");
            // Only assets use this subtree. Their normalized hash uniquely identifies the path.
            let mut seen_hashes = HashSet::with_capacity(index.objects.len());
            for obj in index.objects.values() {
                let hash = normalize_asset_hash(&obj.hash)?;
                if !seen_hashes.insert(hash.clone()) {
                    continue;
                }
                let prefix = &hash[..2];
                items.push(DownloadItem {
                    url: format!("{MOJANG_RESOURCES_BASE_URL}/{prefix}/{hash}"),
                    asset_kind: AssetKind::Asset,
                    // 哈希仅含 40 个十六进制字符；扫描线程逐段绑定并校验实际路径。
                    dest_path: objects_dir.join(prefix).join(hash.as_ref()),
                    hash: Some(HashSpec::Sha1(hash.into_owned())),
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
    use std::io::{ErrorKind, Read};

    use sha1::{Digest, Sha1};

    if expected_size.is_some_and(|size| len != size) {
        return false;
    }
    if let Some(expected) = expected_sha1.filter(|_| verify_hash) {
        let mut sha = Sha1::new();
        let mut buf = [0u8; crate::storage::HASH_BUFFER_BYTES];
        loop {
            match file.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => sha.update(&buf[..n]),
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(_) => return false,
            }
        }
        return hex::encode(sha.finalize()).eq_ignore_ascii_case(expected);
    }
    true
}

/// 同步流式计算本地文件的小写十六进制 SHA-1 摘要。
pub fn compute_file_sha1(path: &Path) -> DmcResult<String> {
    compute_file_sha1_sync(path)
}
