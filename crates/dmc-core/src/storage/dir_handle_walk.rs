//! `BoundDir` 受信任根目录绑定（兼容系统级合法挂载软链祖先、剥离 Windows `\\?\` 前缀）与纯句柄目录遍历扩展。

use std::borrow::Cow;
use std::fs::{self, File};
use std::path::{Component, Path, PathBuf};

use super::BoundDir;
use crate::storage::metadata_dir::RawBoundChild;
use crate::storage::paths::is_symlink_or_reparse;
use crate::{DmcError, DmcResult};

/// 绑定目录内子条目的句柄分类结果。
pub(crate) enum BoundChildKind {
    /// 条目不存在。
    Missing,
    /// 条目是软链或 Windows 重解析点。
    SkippedLink,
    /// 条目是非常规特殊文件（FIFO/设备/Socket）。
    Special,
    /// 条目是已打开且已验证的普通文件及其字节长度。
    File(File, u64),
    /// 条目是已绑定的真实子目录。
    Dir(BoundDir),
}

/// 将 Windows `canonicalize()` 产出的常规 `\\?\X:\...` 或 `\\?\UNC\s\p`（UTF-16 长度 `< 248` 且无尾点/尾空格段）
/// 还原为标准 Win32 路径，避免 `-Djava.library.path=\\?\...` 破坏旧版 Java `WinNTFileSystem` 与 LWJGL。
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn strip_safe_windows_verbatim(raw: &str) -> Cow<'_, str> {
    let safe_segments = |body: &str| {
        body.split('\\')
            .filter(|seg| !seg.is_empty())
            .all(|seg| !seg.ends_with([' ', '.']))
    };
    if let Some(unc_rest) = raw.strip_prefix(r"\\?\UNC\") {
        let candidate = format!(r"\\{unc_rest}");
        if candidate.encode_utf16().count() < 248 && safe_segments(unc_rest) {
            return Cow::Owned(candidate);
        }
        return Cow::Borrowed(raw);
    }
    if let Some(disk_rest) = raw.strip_prefix(r"\\?\") {
        let bytes = disk_rest.as_bytes();
        let is_drive = bytes.len() >= 2
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && (bytes.len() == 2 || bytes[2] == b'\\');
        if is_drive && disk_rest.encode_utf16().count() < 248 && safe_segments(&disk_rest[2..]) {
            return Cow::Borrowed(disk_rest);
        }
    }
    Cow::Borrowed(raw)
}

fn normalize_canonical_path(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    if let Some(s) = path.to_str() {
        if let Cow::Borrowed(stripped) = strip_safe_windows_verbatim(s) {
            if stripped.len() != s.len() {
                return PathBuf::from(stripped);
            }
        } else if let Cow::Owned(stripped) = strip_safe_windows_verbatim(s) {
            return PathBuf::from(stripped);
        }
    }
    path
}

/// 解析 Unix 顶层由 `root (uid == 0)` 创建的系统根目录软链别名（如 macOS `/var`/`/tmp`、
/// Fedora Silverblue `/home -> var/home`、`/mnt -> var/mnt`），同时严格保留所有下级目录的无跟随逐段校验。
pub(super) fn resolve_os_root_alias(path: PathBuf) -> PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let mut comps = path.components();
        if comps.next() == Some(Component::RootDir) {
            if let Some(Component::Normal(first)) = comps.next() {
                let top = Path::new("/").join(first);
                if let Ok(lmeta) = fs::symlink_metadata(&top) {
                    if is_symlink_or_reparse(&lmeta) && lmeta.uid() == 0 {
                        if let Ok(canon_top) = top.canonicalize() {
                            let rest: PathBuf = comps.collect();
                            return if rest.as_os_str().is_empty() {
                                canon_top
                            } else {
                                canon_top.join(rest)
                            };
                        }
                    }
                }
            }
        }
    }
    path
}

impl BoundDir {
    /// 绑定已存在且受信任的根目录（如实例根、`game_dir`、公共池根、导出父目录或已通过 L3 校验的外部根）：
    /// 先以 `symlink_metadata` 拒绝目标自身为软链/重解析点，再规范化父路径以兼容系统级合法祖先挂载软链
    /// （如 Fedora Silverblue `/home -> /var/home`），随后通过 `BoundDir::open` 绑定真实目录句柄。
    pub(crate) fn open_trusted_root(path: &Path) -> DmcResult<Self> {
        let meta = fs::symlink_metadata(path).map_err(|err| {
            if err.kind() == std::io::ErrorKind::NotFound {
                DmcError::not_found("Target directory does not exist")
            } else {
                DmcError::from(err)
            }
        })?;
        if is_symlink_or_reparse(&meta) {
            return Err(DmcError::sandbox_violation(
                "Target root cannot be a symbolic link or reparse point",
            ));
        }
        if !meta.is_dir() {
            return Err(DmcError::sandbox_violation(
                "Target root is not a directory",
            ));
        }
        let absolute = std::path::absolute(path)?;
        let resolved = match absolute.parent().zip(absolute.file_name()) {
            Some((parent, leaf)) => normalize_canonical_path(parent.canonicalize()?).join(leaf),
            None => normalize_canonical_path(absolute),
        };
        Self::open(&resolved)
    }

    /// 绑定或逐级创建受信任的目标目录：
    /// - 若目标目录自身已存在，拒绝其本身为软链/重解析点；
    /// - 若目标尚不存在、向上回溯命中的祖先是合法目录软链（如 macOS `/tmp`、`/var` 或 `/mnt/ssd` 软链挂载点），
    ///   核验其指向真实目录后规范化绑定，再通过 `ensure_subdir` 逐段无跟随创建缺失尾段。
    pub(crate) fn open_or_create_trusted_root(path: &Path) -> DmcResult<Self> {
        if path.components().any(|c| c == Component::ParentDir) {
            return Err(DmcError::sandbox_violation(
                "Unexpected parent directory component",
            ));
        }
        let absolute = std::path::absolute(path)?;
        let mut existing = absolute.as_path();
        let mut tail: Vec<&std::ffi::OsStr> = Vec::new();
        let meta = loop {
            match fs::symlink_metadata(existing) {
                Ok(meta) => break meta,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                    let Some((parent, name)) = existing.parent().zip(existing.file_name()) else {
                        return Err(err.into());
                    };
                    tail.push(name);
                    existing = parent;
                }
                Err(err) => return Err(err.into()),
            }
        };

        if tail.is_empty() {
            return Self::open_trusted_root(existing);
        }

        let bound_base = if is_symlink_or_reparse(&meta) {
            let target_meta = fs::metadata(existing).map_err(|_| {
                DmcError::sandbox_violation("Ancestor symbolic link target is invalid")
            })?;
            if !target_meta.is_dir() {
                return Err(DmcError::sandbox_violation(
                    "Ancestor symbolic link does not point to a directory",
                ));
            }
            let canon = normalize_canonical_path(existing.canonicalize()?);
            Self::open(&canon)?
        } else {
            if !meta.is_dir() {
                return Err(DmcError::sandbox_violation(
                    "Target ancestor is not a directory",
                ));
            }
            Self::open_trusted_root(existing)?
        };

        let mut rel = PathBuf::new();
        for seg in tail.into_iter().rev() {
            rel.push(seg);
        }
        bound_base.ensure_subdir(&rel)
    }

    /// 返回同一目录下的显示路径，供恢复检查定位子项。
    pub(crate) fn child_path(&self, name: &str) -> PathBuf {
        self.path().join(name)
    }

    /// 通过绑定目录描述符枚举所有子项名称并按字典序稳定排序（Unix 使用 `fdopendir`）。
    pub(crate) fn sorted_entry_names(&self) -> DmcResult<Vec<String>> {
        let mut names = self.metadata_dir().names()?;
        names.sort();
        Ok(names)
    }

    /// 从当前绑定目录单次无跟随打开单个子项并返回分类结果。
    pub(crate) fn open_child_entry(&self, child: &str) -> DmcResult<BoundChildKind> {
        let valid = super::name(Component::Normal(child.as_ref()))?;
        match self.metadata_dir().open_child_raw(valid)? {
            RawBoundChild::Missing => Ok(BoundChildKind::Missing),
            RawBoundChild::SkippedLink => Ok(BoundChildKind::SkippedLink),
            RawBoundChild::Special => Ok(BoundChildKind::Special),
            RawBoundChild::File(f, len) => Ok(BoundChildKind::File(f, len)),
            RawBoundChild::Dir(dir) => Ok(BoundChildKind::Dir(Self::from_metadata(
                dir,
                self.path().join(valid),
            )?)),
        }
    }
}
