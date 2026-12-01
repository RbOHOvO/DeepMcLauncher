//! 共享池路径校验，统一约束远端清单、缓存及加载器生成的文件路径。

use std::borrow::Cow;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use super::SharedPool;
use crate::mc::{maven_coord_to_rel_path, AssetIndexJson, VersionJson};
use crate::storage::{clone_io::is_link, locks::validate_version_segment};
use crate::{DmcError, DmcResult};

impl SharedPool {
    /// 返回共享资源目录。
    pub fn assets_dir(&self) -> PathBuf {
        self.pool_root.join("assets")
    }

    /// 返回资源索引目录。
    pub fn asset_indexes_dir(&self) -> PathBuf {
        self.assets_dir().join("indexes")
    }

    /// 校验资源索引 ID 并定位索引文件。
    pub fn asset_index_path(&self, index_id: &str) -> DmcResult<PathBuf> {
        validate_version_segment(index_id)?;
        self.checked_file(&format!("assets/indexes/{index_id}.json"))
    }

    /// 校验 SHA-1 并定位按前两位分桶的资源对象。
    pub fn asset_object_path(&self, sha1_hash: &str) -> DmcResult<PathBuf> {
        let hash = normalize_asset_hash(sha1_hash)?;
        self.checked_file(&format!("assets/objects/{}/{hash}", &hash[..2]))
    }

    /// 返回 Maven 依赖库目录。
    pub fn libraries_dir(&self) -> PathBuf {
        self.pool_root.join("libraries")
    }

    /// 校验 Maven 相对路径并定位依赖库文件。
    pub fn library_path(&self, rel_path: &str) -> DmcResult<PathBuf> {
        self.checked_file(&format!("libraries/{rel_path}"))
    }

    /// 校验加载器返回的相对路径或已拼接的公共池内路径。
    pub(crate) fn loader_library_path(&self, path: &Path) -> DmcResult<PathBuf> {
        if !path.is_absolute() {
            return self.library_path(path.to_str().ok_or_else(invalid_path)?);
        }
        let relative = path
            .strip_prefix(self.libraries_dir())
            .map_err(|_| DmcError::sandbox_violation("加载器依赖必须位于共享库目录内。"))?;
        let parts: Vec<&str> = relative
            .components()
            .map(|part| match part {
                Component::Normal(name) => name.to_str().ok_or_else(invalid_path),
                _ => Err(invalid_path()),
            })
            .collect::<DmcResult<_>>()?;
        self.library_path(&parts.join("/"))
    }

    /// 返回原版版本目录。
    pub fn versions_dir(&self) -> PathBuf {
        self.pool_root.join("versions")
    }

    /// 校验版本 ID 并定位客户端 JAR。
    pub fn client_jar_path(&self, version_id: &str) -> DmcResult<PathBuf> {
        validate_version_segment(version_id)?;
        self.checked_file(&format!("versions/{version_id}/{version_id}.jar"))
    }

    /// 校验版本 ID 并定位版本详情清单。
    pub fn version_json_path(&self, version_id: &str) -> DmcResult<PathBuf> {
        validate_version_segment(version_id)?;
        self.checked_file(&format!("versions/{version_id}/{version_id}.json"))
    }

    /// 返回受管 Java 运行时目录。
    pub fn runtimes_dir(&self) -> PathBuf {
        self.pool_root.join("runtimes")
    }

    /// 返回公共辅助工具目录。
    pub fn tools_dir(&self) -> PathBuf {
        self.pool_root.join("tools")
    }

    /// 校验版本、资源索引及所有依赖路径，包括当前平台不使用的库或原生分类器。
    pub fn validate_version(&self, version: &VersionJson) -> DmcResult<()> {
        self.version_json_path(&version.id)?;
        self.client_jar_path(&version.id)?;
        if let Some(index) = &version.asset_index {
            self.asset_index_path(&index.id)?;
        }
        if let Some(assets) = &version.assets {
            validate_version_segment(assets)?;
        }
        for lib in &version.libraries {
            if let Some(downloads) = &lib.downloads {
                if let Some(artifact) = &downloads.artifact {
                    let rel = match &artifact.path {
                        Some(path) => path.clone(),
                        None => maven_coord_to_rel_path(&lib.name)?,
                    };
                    self.library_path(&rel)?;
                } else if downloads.classifiers.is_empty() && lib.natives.is_empty() {
                    self.library_path(&maven_coord_to_rel_path(&lib.name)?)?;
                }
                for (classifier, artifact) in &downloads.classifiers {
                    let rel = match &artifact.path {
                        Some(path) => path.clone(),
                        None => maven_coord_to_rel_path(&format!("{}:{classifier}", lib.name))?,
                    };
                    self.library_path(&rel)?;
                }
            } else {
                self.library_path(&maven_coord_to_rel_path(&lib.name)?)?;
            }
        }
        Ok(())
    }

    /// 校验资源索引中的每个对象及其目标路径。
    pub fn validate_asset_index(&self, index: &AssetIndexJson) -> DmcResult<()> {
        for object in index.objects.values() {
            self.asset_object_path(&object.hash)?;
        }
        Ok(())
    }

    fn checked_file(&self, rel: &str) -> DmcResult<PathBuf> {
        let mut segments = rel.split('/').peekable();
        if !segments.clone().all(valid_segment) {
            return Err(invalid_path());
        }
        let mut path = self.pool_root.clone();
        check_entry(&path, true)?;
        while let Some(part) = segments.next() {
            path.push(part);
            check_entry(&path, segments.peek().is_some())?;
        }
        Ok(path)
    }
}

/// Whether a single file name is portable and safe to append on Windows.
pub(crate) fn valid_segment(part: &str) -> bool {
    let stem = part.split('.').next().unwrap_or_default().trim_end();
    let upper = stem.to_ascii_uppercase();
    let numbered_device = upper
        .strip_prefix("COM")
        .or_else(|| upper.strip_prefix("LPT"))
        .is_some_and(|n| {
            matches!(
                n,
                "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        });
    !part.is_empty()
        && !part.ends_with(['.', ' '])
        && !part.contains(['\\', ':', '<', '>', '"', '|', '?', '*'])
        && !part.chars().any(char::is_control)
        && !matches!(
            upper.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        )
        && !numbered_device
}

fn invalid_path() -> DmcError {
    DmcError::invalid_params("共享池文件路径包含无效的文件名。")
}

fn check_entry(path: &Path, directory: bool) -> DmcResult<()> {
    match std::fs::symlink_metadata(path) {
        Ok(meta)
            if !is_link(&meta)
                && (if directory {
                    meta.is_dir()
                } else {
                    meta.is_file()
                }) =>
        {
            Ok(())
        }
        Ok(_) => Err(DmcError::sandbox_violation(
            "共享池路径包含链接或非预期的文件类型。",
        )),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

/// 校验资源对象 SHA-1，并返回规范的小写表示。
pub(super) fn normalize_asset_hash(sha1_hash: &str) -> DmcResult<Cow<'_, str>> {
    if sha1_hash.len() != 40 || !sha1_hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(DmcError::invalid_params(
            "资源 SHA-1 必须为 40 位十六进制。",
        ));
    }
    if sha1_hash.bytes().any(|b| b.is_ascii_uppercase()) {
        Ok(Cow::Owned(sha1_hash.to_ascii_lowercase()))
    } else {
        Ok(Cow::Borrowed(sha1_hash))
    }
}
