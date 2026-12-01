//! 从文件系统根逐段绑定目录，并通过已打开的父目录读写普通文件。

use std::path::{Component, Path, PathBuf};

mod target;
pub(crate) use target::BoundTarget;
/// 同卷文件的预暂存与最终指纹比较。
pub(crate) mod prepared;
#[path = "dir_handle_walk.rs"]
mod walk;
#[cfg(test)]
pub(crate) use walk::strip_safe_windows_verbatim;
pub(crate) use walk::BoundChildKind;

use super::metadata_dir::MetadataDir;
use crate::{DmcError, DmcResult, ErrorCode};

/// 目录句柄与其打开时的路径和身份。
pub(crate) struct BoundDir {
    dir: MetadataDir,
    path: PathBuf,
    identity: (u64, u64),
}

impl BoundDir {
    /// 按绝对路径逐段打开目录，拒绝软链或重解析点。
    pub(crate) fn open(path: &Path) -> DmcResult<Self> {
        Self::bind(path, false)
    }

    /// 按绝对路径逐段打开目录，安全创建缺失项并拒绝软链或重解析点。
    pub(crate) fn open_or_create(path: &Path) -> DmcResult<Self> {
        Self::bind(path, true)
    }

    fn bind(path: &Path, create: bool) -> DmcResult<Self> {
        if path.components().any(|part| part == Component::ParentDir) {
            return Err(DmcError::sandbox_violation(
                "Unexpected parent directory component",
            ));
        }
        let path = walk::resolve_os_root_alias(std::path::absolute(path)?);
        let mut anchor = PathBuf::new();
        let mut components = path.components().peekable();
        while matches!(
            components.peek(),
            Some(Component::Prefix(_) | Component::RootDir)
        ) {
            anchor.push(components.next().expect("peeked component").as_os_str());
        }
        if !anchor.is_absolute() {
            return Err(DmcError::sandbox_violation(
                "Expected an absolute directory",
            ));
        }
        let mut dir = MetadataDir::open(&anchor)?;
        for component in components {
            let name = name(component)?;
            anchor.push(name);
            dir = match dir.child(name) {
                Err(err) if create && err.code == ErrorCode::NotFound => dir.ensure_directory(name),
                result => result,
            }
            .map_err(directory_error)?;
        }
        Self::new(dir, anchor)
    }

    /// 将存储层已打开的目录绑定到其规范路径。
    pub(super) fn from_metadata(dir: MetadataDir, path: PathBuf) -> DmcResult<Self> {
        Self::new(dir, path)
    }

    fn new(dir: MetadataDir, path: PathBuf) -> DmcResult<Self> {
        let identity = dir.identity()?;
        Ok(Self {
            dir,
            path,
            identity,
        })
    }

    /// 复核路径仍指向同一个目录。实际操作仍使用绑定句柄。
    pub(crate) fn verify(&self) -> DmcResult<()> {
        if Self::open(&self.path).is_ok_and(|current| current.identity == self.identity) {
            Ok(())
        } else {
            Err(DmcError::conflict("Bound directory was replaced or moved"))
        }
    }

    /// 返回底层绑定目录句柄，供同模块目录遍历复用，避免按路径重新打开根。
    pub(super) fn metadata_dir(&self) -> &MetadataDir {
        &self.dir
    }

    /// 返回绑定时使用的目录路径。
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// 复制已绑定的目录句柄（Unix `dup`，Windows 共享祖先句柄保护链）。
    pub(crate) fn try_clone(&self) -> DmcResult<Self> {
        Ok(Self {
            dir: self.dir.duplicate()?,
            path: self.path.clone(),
            identity: self.identity,
        })
    }

    /// 逐段打开或创建相对子目录链，拒绝任何软链或重解析点组件。
    pub(crate) fn ensure_subdir(&self, relative: &Path) -> DmcResult<Self> {
        let mut cur = self.try_clone()?;
        for comp in relative.components() {
            cur = cur.child(name(comp)?, true)?;
        }
        Ok(cur)
    }

    /// 逐段只读打开相对子目录链；任意一段不存在时返回 `Ok(None)`，遇软链/非目录返回错误。
    pub(crate) fn open_subdir(&self, relative: &Path) -> DmcResult<Option<Self>> {
        let mut cur = self.try_clone()?;
        for comp in relative.components() {
            match cur.child(name(comp)?, false) {
                Ok(next) => cur = next,
                Err(err) if err.code == ErrorCode::NotFound => return Ok(None),
                Err(err) => return Err(err),
            }
        }
        Ok(Some(cur))
    }

    /// 通过已打开目录递归清理一个子目录，拒绝跟随链接。
    pub(crate) fn remove_dir_tree_bound(&self, child: &str) -> DmcResult<()> {
        let child = name(Component::Normal(child.as_ref()))?;
        self.verify()?;
        self.dir.remove_dir_tree_bound(child)
    }

    /// Remove the verified child only if it is still empty at the moment of removal.
    pub(crate) fn remove_empty_child(&self, child: &str, dir: Self) -> DmcResult<()> {
        let child = name(Component::Normal(child.as_ref()))?;
        self.verify()?;
        if self.path.join(child) != dir.path {
            return Err(DmcError::conflict("Unexpected child directory parent"));
        }
        dir.verify()?;
        let identity = dir.identity;
        drop(dir);
        self.dir.remove_checked(child, true, identity)?;
        self.sync()
    }

    /// Remove the exact directory whose marker was checked; keep the marker until the final unlink.
    pub(crate) fn remove_marked_child(
        &self,
        child: &str,
        dir: Self,
        marker: &str,
    ) -> DmcResult<()> {
        let child = name(Component::Normal(child.as_ref()))?;
        let marker = name(Component::Normal(marker.as_ref()))?;
        if self.path.join(child) != dir.path {
            return Err(DmcError::conflict("Unexpected tombstone parent"));
        }
        dir.verify()?;
        self.dir.remove_marked_child(child, dir.dir, marker)
    }

    /// 同步已绑定目录中的名称变更。
    pub(crate) fn sync(&self) -> DmcResult<()> {
        self.dir.sync()
    }

    /// 在已绑定目录下独占发布名称（包括存档目录）。
    pub(crate) fn publish_child(&self, from: &str, to: &str) -> DmcResult<()> {
        name(Component::Normal(from.as_ref()))?;
        name(Component::Normal(to.as_ref()))?;
        self.verify()?;
        self.dir.publish(from, to)
    }

    /// 在已绑定目录下打开或创建一个真实子目录。
    pub(crate) fn child(&self, child: &str, create: bool) -> DmcResult<Self> {
        let child = name(Component::Normal(child.as_ref()))?;
        let dir = if create {
            self.dir.ensure_directory(child)
        } else {
            self.dir.child(child)
        }
        .map_err(directory_error)?;
        Self::new(dir, self.path.join(child))
    }

    /// 独占创建并绑定新的子目录。
    pub(crate) fn create_child(&self, child: &str) -> DmcResult<Self> {
        let child = name(Component::Normal(child.as_ref()))?;
        self.verify()?;
        self.dir.mkdir(child)?;
        self.child(child, false)
    }

    /// 在已绑定目录内原子替换单个文件。
    pub(super) fn write_file(&self, file: &str, bytes: &[u8]) -> DmcResult<()> {
        self.verify()?;
        self.dir
            .replace(name(Component::Normal(file.as_ref()))?, bytes)
    }

    /// 在当前目录内绑定单个文件名。
    pub(crate) fn file(self, file: &Path) -> DmcResult<BoundTarget> {
        let component = file
            .components()
            .next()
            .filter(|_| file.components().count() == 1)
            .ok_or_else(|| DmcError::sandbox_violation("Expected a single filename"))?;
        Ok(BoundTarget {
            parent: self,
            name: name(component)?.to_owned(),
        })
    }

    /// 从绑定根逐段打开相对文件的父目录，可按需创建缺失目录。
    pub(crate) fn target(&self, relative: &Path, create: bool) -> DmcResult<BoundTarget> {
        let parent = relative
            .parent()
            .ok_or_else(|| DmcError::sandbox_violation("Missing file parent"))?;
        let mut path = self.path.clone();
        let mut dir = None;
        for comp in parent.components() {
            let name = name(comp)?;
            let previous = dir.as_ref().unwrap_or(&self.dir);
            dir = Some(
                if create {
                    previous.ensure_directory(name)
                } else {
                    previous.child(name)
                }
                .map_err(directory_error)?,
            );
            path.push(name);
        }
        let dir = match dir {
            Some(dir) => dir,
            None => self.dir.duplicate()?,
        };
        let filename = relative
            .file_name()
            .ok_or_else(|| DmcError::sandbox_violation("Missing filename"))?;
        Self::new(dir, path)?.file(Path::new(filename))
    }
}

fn name(component: Component<'_>) -> DmcResult<&str> {
    if let Component::Normal(value) = component {
        if let Some(value) = value.to_str() {
            if !matches!(value, "" | "." | "..")
                && !value.contains('/')
                && (!cfg!(windows) || !value.contains([':', '\\']))
            {
                return Ok(value);
            }
        }
    }
    Err(DmcError::sandbox_violation(
        "Invalid filename or directory component",
    ))
}

fn directory_error(err: DmcError) -> DmcError {
    if err.code == ErrorCode::NotFound {
        err
    } else {
        DmcError::sandbox_violation("Cannot bind directory component")
    }
}
