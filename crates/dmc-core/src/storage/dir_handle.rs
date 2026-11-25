//! 从文件系统根逐段绑定目录，并通过已打开的父目录读写普通文件。

use std::fs::File;
use std::io;
use std::path::{Component, Path, PathBuf};

use super::api_endpoint::{digest_stream, replace_stream};
/// 同卷文件的预暂存与最终指纹比较。
pub(crate) mod prepared;

use super::metadata_dir::{file_identity, MetadataDir};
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
        let path = std::path::absolute(path)?;
        // 保留 macOS 自带的根目录别名，其他路径组件仍逐层拒绝链接。
        #[cfg(target_os = "macos")]
        let path = ["/var", "/tmp"]
            .into_iter()
            .find_map(|alias| {
                path.strip_prefix(alias)
                    .ok()
                    .map(|rest| Path::new("/private").join(&alias[1..]).join(rest))
            })
            .unwrap_or(path);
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

    /// 返回同一目录下的显示路径，供只读检查。
    pub(crate) fn child_path(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }

    /// 通过已打开目录递归清理一个子目录，拒绝跟随链接。
    pub(crate) fn remove_dir_tree_bound(&self, child: &str) -> DmcResult<()> {
        let child = name(Component::Normal(child.as_ref()))?;
        self.verify()?;
        self.dir.remove_dir_tree_bound(child)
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
    pub(super) fn create_child(&self, child: &str) -> DmcResult<Self> {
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

/// 普通文件的单段名称及已绑定父目录。
pub(crate) struct BoundTarget {
    parent: BoundDir,
    name: String,
}

impl BoundTarget {
    /// 返回用于审批与错误显示的绝对路径。
    pub(crate) fn path(&self) -> PathBuf {
        self.parent.path.join(&self.name)
    }

    /// 返回用于目标互斥的物理父目录标识及单段文件名。
    pub(crate) fn directory_identity_and_name(&self) -> ((u64, u64), &str) {
        (self.parent.identity, &self.name)
    }

    /// 在同一个绑定目录中定位另一个文件。
    pub(crate) fn sibling(&self, name: &Path) -> DmcResult<Self> {
        self.parent.target(name, false)
    }

    /// 在目标父目录下绑定专用暂存目录。
    pub(crate) fn staging_dir(&self, name: &str) -> DmcResult<BoundDir> {
        self.parent.verify()?;
        self.parent.child(name, true)
    }

    /// 在绑定目录内独占创建可读写的临时文件。
    pub(crate) fn create_new(&self) -> DmcResult<File> {
        self.parent.verify()?;
        self.parent.dir.create_temp(&self.name)
    }

    /// 以不跟随链接的方式打开普通文件，缺失时返回空值。
    pub(crate) fn open(&self) -> DmcResult<Option<(File, u64)>> {
        match self.parent.dir.open_file(&self.name) {
            Ok(file) => Ok(Some(file)),
            Err(err) if err.code == ErrorCode::NotFound => Ok(None),
            Err(err) => Err(err),
        }
    }

    /// 在绑定的实例元数据目录发布恢复日志。
    pub(crate) fn write_pending(&self, journal: &super::PendingOpJournal) -> DmcResult<()> {
        self.parent.verify()?;
        super::snapshots_io::write_pending_at(&self.parent.dir, journal)
    }

    /// 在字节预算内读取绑定的普通文件。
    pub(crate) fn read_bounded(&self, max_bytes: u64) -> DmcResult<Vec<u8>> {
        self.parent.dir.read_bounded(&self.name, max_bytes)
    }

    /// 从绑定目录读取当前文件的 SHA-256。
    pub(crate) fn sha(&self) -> DmcResult<Option<String>> {
        self.open()?
            .map(|(file, _)| digest_stream(file, io::sink()).map(|(sha, _)| sha))
            .transpose()
    }

    /// 在绑定目录内写入并刷盘独占临时文件，复核后原子替换。
    pub(crate) fn replace(&self, write: impl FnOnce(&mut File) -> DmcResult<()>) -> DmcResult<()> {
        self.parent.verify()?;
        self.open()?;
        replace_stream(&self.parent.dir, &self.path(), |file| {
            write(file)?;
            self.open()?;
            self.parent.verify()
        })
    }

    /// 复制并校验同一批源文件字节，然后才发布目标。
    pub(crate) fn copy_verified(&self, source: File, expected: &str) -> DmcResult<()> {
        self.replace(|output| {
            if digest_stream(source, output)?.0 != expected {
                return Err(DmcError::hash_mismatch("Staged file changed"));
            }
            Ok(())
        })
    }

    /// 在已验证的两个父目录句柄之间原子改名。
    pub(crate) fn rename_to(&self, dest: &Self) -> DmcResult<()> {
        self.rename_checked(dest, None, || Ok(()))
    }

    /// 重命名前确认名称仍指向已校验的源文件句柄。
    pub(crate) fn rename_verified(&self, dest: &Self, verified: &File) -> DmcResult<()> {
        self.rename_checked(dest, Some(file_identity(verified)?), || Ok(()))
    }

    fn rename_checked(
        &self,
        dest: &Self,
        expected: Option<(u64, u64)>,
        before_rename: impl FnOnce() -> DmcResult<()>,
    ) -> DmcResult<()> {
        self.parent.verify()?;
        dest.parent.verify()?;
        dest.open()?;
        before_rename()?;
        let open_source = || {
            self.open()?
                .map(|(source, _)| source)
                .ok_or_else(|| DmcError::not_found("Bound rename source disappeared"))
        };
        if let Some(expected) = expected {
            #[cfg(unix)]
            return self.parent.dir.rename_verified(
                &self.name,
                &dest.parent.dir,
                &dest.name,
                expected,
            );
            #[cfg(windows)]
            {
                let source = self.parent.dir.open_staged_file(&self.name)?;
                if file_identity(&source)? != expected {
                    return Err(DmcError::conflict(
                        "Staged file identity changed before publication",
                    ));
                }
                return self
                    .parent
                    .dir
                    .rename_to(&self.name, &dest.parent.dir, &dest.name);
            }
        }
        open_source()?;
        self.parent
            .dir
            .rename_to(&self.name, &dest.parent.dir, &dest.name)
    }

    /// 通过已绑定父目录移除文件。
    pub(crate) fn unlink(&self) -> DmcResult<()> {
        self.parent.verify()?;
        self.parent.dir.unlink(&self.name)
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
