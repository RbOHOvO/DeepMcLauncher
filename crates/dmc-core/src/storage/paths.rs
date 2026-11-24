//! Application-owned paths. The selected data root is a directory dedicated to DMC.
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use directories::BaseDirs;
use uuid::Uuid;

use crate::error::{DmcError, DmcResult};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FsPaths {
    pub app_dir: PathBuf,
    pub data_root: PathBuf,
}

impl FsPaths {
    pub fn from_roots(app_dir: impl Into<PathBuf>, data_root: impl Into<PathBuf>) -> Self {
        Self {
            app_dir: app_dir.into(),
            data_root: data_root.into(),
        }
    }

    /// Resolve the OS-specific AppDir and honor an existing config.toml's data_root.
    pub fn detect() -> DmcResult<Self> {
        let base =
            BaseDirs::new().ok_or_else(|| DmcError::internal("Cannot locate user directories"))?;
        #[cfg(any(target_os = "macos", windows))]
        let app_dir = base.data_dir().join("DeepMinecraft");
        #[cfg(not(any(target_os = "macos", windows)))]
        let app_dir = base.data_dir().join("deep-minecraft");
        let config = super::ConfigStore::new(&app_dir).load()?;
        Ok(Self::from_roots(
            app_dir,
            config
                .data_root
                .unwrap_or_else(|| base.home_dir().join("DeepMinecraftData")),
        ))
    }

    pub fn ensure_app_dirs(&self) -> DmcResult<()> {
        ensure_tree(&self.app_dir, &["global_sessions", "run", "logs"])
    }

    pub fn ensure_data_dirs(&self) -> DmcResult<()> {
        ensure_tree(
            &self.data_root,
            &[
                "pool",
                "pool/assets",
                "pool/libraries",
                "pool/runtimes",
                "pool/tools",
                "instances",
                "clones",
                "trash",
                "trash/blobs",
                "cache",
                "cache/downloads",
                "cache/manifests",
                "cache/zh_index",
                "cache/artifacts",
            ],
        )?;
        self.check_same_volume()
    }

    pub fn instances_dir(&self) -> PathBuf {
        self.data_root.join("instances")
    }

    pub fn db_path(&self) -> PathBuf {
        self.app_dir.join("app.db")
    }

    /// Compare the actual mounted volumes, including mounted subdirectories.
    pub fn check_same_volume(&self) -> DmcResult<()> {
        let instances = self.instances_dir();
        let volume = volume_id(&instances)?;
        for target in [
            self.data_root.join("clones"),
            self.data_root.join("trash/blobs"),
        ] {
            if volume_id(&target)? != volume {
                return Err(DmcError::invalid_params(
                    "instances, clones and trash/blobs must share a volume",
                ));
            }
            #[cfg(windows)]
            probe_rename(&instances, &target)?;
        }
        Ok(())
    }
}

pub(super) fn ensure_tree(root: &Path, children: &[&str]) -> DmcResult<()> {
    if !root.exists() {
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.recursive(true).create(root)?;
    }
    let root = std::rc::Rc::new(MetadataDir::open(root)?);
    root.tighten_permissions()?;
    for child in children {
        let mut parent = root.clone();
        for name in child.split('/') {
            parent = parent.ensure_child(name)?;
            parent.tighten_permissions()?;
        }
    }
    Ok(())
}

pub(super) fn is_link(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0 // FILE_ATTRIBUTE_REPARSE_POINT (includes junctions)
    }
    #[cfg(unix)]
    {
        meta.is_symlink()
    }
}

#[cfg(unix)]
fn volume_id(path: &Path) -> io::Result<u64> {
    use std::os::unix::fs::MetadataExt;
    Ok(fs::metadata(path)?.dev())
}

#[cfg(windows)]
fn volume_id(path: &Path) -> io::Result<u32> {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use std::ptr::null_mut;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetVolumeInformationByHandleW(
            handle: *mut std::ffi::c_void,
            name: *mut u16,
            name_size: u32,
            serial: *mut u32,
            max_component: *mut u32,
            flags: *mut u32,
            fs_name: *mut u16,
            fs_size: u32,
        ) -> i32;
    }
    let dir = OpenOptions::new()
        .read(true)
        .custom_flags(0x02000000)
        .open(path)?; // FILE_FLAG_BACKUP_SEMANTICS
    let mut serial = 0;
    // The handle stays open; only the volume serial number is requested.
    if unsafe {
        GetVolumeInformationByHandleW(
            dir.as_raw_handle(),
            null_mut(),
            0,
            &mut serial,
            null_mut(),
            null_mut(),
            null_mut(),
            0,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(serial)
}

#[cfg(windows)]
fn probe_rename(from: &Path, to: &Path) -> io::Result<()> {
    let name = format!(".dmc-volume-{}", Uuid::new_v4());
    let source = from.join(&name);
    let dest = to.join(name);
    File::create_new(&source)?;
    if let Err(err) = fs::rename(&source, &dest) {
        fs::remove_file(source)?;
        return Err(err);
    }
    fs::remove_file(dest)
}

#[cfg(windows)]
fn atomic_write(path: &Path, bytes: &[u8]) -> DmcResult<()> {
    let dir = path
        .parent()
        .ok_or_else(|| DmcError::invalid_params("Missing target directory"))?;
    let tmp = dir.join(format!(".{}.tmp", Uuid::new_v4()));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    let mut file = options.open(&tmp)?;
    let result = (|| -> io::Result<()> {
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, path)
    })();
    if let Err(error) = result {
        let _ = fs::remove_file(tmp);
        return Err(error.into());
    }
    sync_dir(dir)
}

pub(super) fn sync_dir(path: &Path) -> DmcResult<()> {
    #[cfg(unix)]
    File::open(path)?.sync_all()?;
    #[cfg(windows)]
    let _ = path; // Win32 lacks a general unprivileged directory fsync.
    Ok(())
}

// Open each metadata directory relative to its already verified parent. Unix *at calls bind
// lookup and use to the same descriptor. Windows denies directory rename while the chain is held.
#[cfg(target_os = "macos")]
pub(super) const NOFOLLOW: i32 = 0x100;
#[cfg(all(
    target_os = "linux",
    any(
        target_arch = "aarch64",
        target_arch = "arm",
        target_arch = "powerpc",
        target_arch = "powerpc64"
    )
))]
pub(super) const NOFOLLOW: i32 = 0x8000;
#[cfg(all(
    target_os = "linux",
    not(any(
        target_arch = "aarch64",
        target_arch = "arm",
        target_arch = "powerpc",
        target_arch = "powerpc64"
    ))
))]
pub(super) const NOFOLLOW: i32 = 0x20000;

pub(super) struct MetadataDir {
    file: File,
    #[cfg(windows)]
    path: PathBuf,
    #[cfg(windows)]
    _parent: Option<std::rc::Rc<MetadataDir>>,
}

impl MetadataDir {
    pub(super) fn open(path: &Path) -> DmcResult<Self> {
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(NOFOLLOW | relative_io::FLAGS.0);
        }
        #[cfg(windows)]
        windows_open(&mut options);
        let file = options.open(path)?;
        Self::checked(Self {
            file,
            #[cfg(windows)]
            path: path.to_owned(),
            #[cfg(windows)]
            _parent: None,
        })
    }

    fn tighten_permissions(&self) -> DmcResult<()> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            self.file
                .set_permissions(fs::Permissions::from_mode(0o700))?;
        }
        Ok(())
    }

    fn checked(dir: Self) -> DmcResult<Self> {
        let meta = dir.file.metadata()?;
        if !meta.is_dir() || is_link(&meta) {
            return Err(DmcError::sandbox_violation("Invalid metadata directory"));
        }
        Ok(dir)
    }

    #[cfg(unix)]
    pub(super) fn child(&self, name: &str) -> DmcResult<Self> {
        Self::checked(Self {
            file: relative_io::open(&self.file, name, false)?,
        })
    }

    #[cfg(windows)]
    pub(super) fn child(self: &std::rc::Rc<Self>, name: &str) -> DmcResult<Self> {
        let mut child = Self::open(&self.path.join(name))?;
        child._parent = Some(self.clone());
        Ok(child)
    }

    fn create_child(&self, name: &str) -> io::Result<()> {
        #[cfg(unix)]
        {
            relative_io::mkdir(&self.file, name)
        }
        #[cfg(windows)]
        {
            fs::create_dir(self.path.join(name))
        }
    }

    pub(super) fn mkdir(&self, name: &str) -> DmcResult<()> {
        self.create_child(name)?;
        self.sync()
    }

    pub(super) fn ensure_child(
        self: &std::rc::Rc<Self>,
        name: &str,
    ) -> DmcResult<std::rc::Rc<Self>> {
        match self.create_child(name) {
            Ok(()) => self.sync()?,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
        Ok(std::rc::Rc::new(self.child(name)?))
    }

    fn sync(&self) -> DmcResult<()> {
        #[cfg(unix)]
        self.file.sync_all()?;
        Ok(())
    }

    pub(super) fn read(&self, name: &str) -> DmcResult<Vec<u8>> {
        use std::io::Read;
        #[cfg(unix)]
        let mut f = relative_io::open(&self.file, name, false)?;
        #[cfg(windows)]
        let mut f = windows_open(OpenOptions::new().read(true)).open(self.path.join(name))?;
        let meta = f.metadata()?;
        if !meta.is_file() || is_link(&meta) {
            return Err(DmcError::sandbox_violation("Invalid metadata file"));
        }
        let mut bytes = Vec::new();
        f.read_to_end(&mut bytes)?;
        Ok(bytes)
    }

    pub(super) fn replace(&self, name: &str, bytes: &[u8]) -> DmcResult<()> {
        #[cfg(windows)]
        {
            atomic_write(&self.path.join(name), bytes)
        }
        #[cfg(unix)]
        {
            let tmp = format!(".{}.tmp", Uuid::new_v4());
            let mut f = relative_io::open(&self.file, &tmp, true)?;
            let result = (|| -> io::Result<()> {
                f.write_all(bytes)?;
                f.sync_all()?;
                drop(f);
                relative_io::rename(&self.file, &tmp, name)
            })();
            if let Err(e) = result {
                let _ = relative_io::unlink(&self.file, &tmp);
                return Err(e.into());
            }
            self.sync()
        }
    }

    pub(super) fn unlink(&self, name: &str) -> DmcResult<()> {
        #[cfg(unix)]
        relative_io::unlink(&self.file, name)?;
        #[cfg(windows)]
        fs::remove_file(self.path.join(name))?;
        self.sync()
    }

    /// Atomically publish a new name without ever replacing a pre-existing directory.
    pub(super) fn publish(&self, from: &str, to: &str) -> DmcResult<()> {
        #[cfg(unix)]
        relative_io::publish(&self.file, from, to)?;
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStrExt;
            #[link(name = "kernel32")]
            unsafe extern "system" {
                fn MoveFileExW(src: *const u16, dst: *const u16, flags: u32) -> i32;
            }
            let wide = |name| {
                self.path
                    .join(name)
                    .as_os_str()
                    .encode_wide()
                    .chain([0])
                    .collect::<Vec<_>>()
            };
            let (src, dst) = (wide(from), wide(to));
            // MOVEFILE_WRITE_THROUGH; no REPLACE_EXISTING and no cross-volume copying.
            if unsafe { MoveFileExW(src.as_ptr(), dst.as_ptr(), 8) } == 0 {
                return Err(io::Error::last_os_error().into());
            }
        }
        self.sync()
    }

    pub(super) fn rename(&self, from: &str, to: &str) -> DmcResult<()> {
        #[cfg(unix)]
        relative_io::rename(&self.file, from, to)?;
        #[cfg(windows)]
        fs::rename(self.path.join(from), self.path.join(to))?;
        self.sync()
    }
}

#[cfg(windows)]
fn windows_open(options: &mut OpenOptions) -> &mut OpenOptions {
    use std::os::windows::fs::OpenOptionsExt;
    options.share_mode(1).custom_flags(0x02200000) // BACKUP_SEMANTICS | OPEN_REPARSE_POINT
}

#[cfg(unix)]
mod relative_io {
    use super::NOFOLLOW;
    use std::{
        ffi::{c_char, c_int, CString},
        fs::File,
        io,
        os::fd::{AsRawFd, FromRawFd},
    };

    unsafe extern "C" {
        fn openat(fd: c_int, path: *const c_char, flags: c_int, ...) -> c_int;
        fn mkdirat(fd: c_int, path: *const c_char, mode: Mode) -> c_int;
        fn unlinkat(fd: c_int, path: *const c_char, flags: c_int) -> c_int;
        fn renameat(fd: c_int, from: *const c_char, newfd: c_int, to: *const c_char) -> c_int;
    }

    #[cfg(target_os = "macos")]
    type Mode = u16;
    #[cfg(target_os = "linux")]
    type Mode = u32;
    // O_CLOEXEC | O_NONBLOCK (avoid blocking on a substituted FIFO), and O_CREAT | O_EXCL | O_WRONLY.
    #[cfg(target_os = "macos")]
    pub(super) const FLAGS: (i32, i32) = (0x01000004, 0xa01);
    #[cfg(target_os = "linux")]
    pub(super) const FLAGS: (i32, i32) = if cfg!(any(
        target_arch = "mips",
        target_arch = "mips64",
        target_arch = "mips32r6",
        target_arch = "mips64r6"
    )) {
        (0x80080, 0x501)
    } else if cfg!(any(target_arch = "sparc", target_arch = "sparc64")) {
        (0x404000, 0xa01)
    } else {
        (0x80800, 0xc1)
    };

    fn component(name: &str) -> io::Result<CString> {
        if name.is_empty() || matches!(name, "." | "..") || name.contains('/') {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Expected a single component",
            ));
        }
        Ok(CString::new(name)?)
    }

    pub(super) fn open(dir: &File, name: &str, create: bool) -> io::Result<File> {
        let name = component(name)?;
        let flags = FLAGS.0 | NOFOLLOW | if create { FLAGS.1 } else { 0 };
        // Valid live descriptor and nul-terminated single component; mode is promoted for varargs.
        let fd = unsafe { openat(dir.as_raw_fd(), name.as_ptr(), flags, 0o600 as c_int) };
        if fd < 0 {
            Err(io::Error::last_os_error())
        } else {
            // openat transfers ownership of a fresh descriptor.
            Ok(unsafe { File::from_raw_fd(fd) })
        }
    }

    pub(super) fn mkdir(dir: &File, name: &str) -> io::Result<()> {
        let name = component(name)?;
        check(unsafe { mkdirat(dir.as_raw_fd(), name.as_ptr(), 0o700) })
    }

    pub(super) fn publish(dir: &File, from: &str, to: &str) -> io::Result<()> {
        let from = component(from)?;
        let to = component(to)?;
        unsafe extern "C" {
            #[cfg_attr(target_os = "linux", link_name = "renameat2")]
            #[cfg_attr(target_os = "macos", link_name = "renameatx_np")]
            fn exclusive_rename(
                fd: c_int,
                src: *const c_char,
                newfd: c_int,
                dst: *const c_char,
                flags: u32,
            ) -> c_int;
        }
        #[cfg(target_os = "macos")]
        let flag = 4; // RENAME_EXCL
        #[cfg(target_os = "linux")]
        let flag = 1; // RENAME_NOREPLACE
        check(unsafe {
            exclusive_rename(
                dir.as_raw_fd(),
                from.as_ptr(),
                dir.as_raw_fd(),
                to.as_ptr(),
                flag,
            )
        })
    }

    pub(super) fn rename(dir: &File, from: &str, to: &str) -> io::Result<()> {
        let from = component(from)?;
        let to = component(to)?;
        check(unsafe { renameat(dir.as_raw_fd(), from.as_ptr(), dir.as_raw_fd(), to.as_ptr()) })
    }

    pub(super) fn unlink(dir: &File, name: &str) -> io::Result<()> {
        let name = component(name)?;
        check(unsafe { unlinkat(dir.as_raw_fd(), name.as_ptr(), 0) })
    }

    fn check(ret: c_int) -> io::Result<()> {
        if ret == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_is_private_and_idempotent() {
        let temp = tempfile::tempdir().unwrap();
        let p = FsPaths::from_roots(temp.path().join("app"), temp.path().join("data"));
        for _ in 0..2 {
            p.ensure_app_dirs().unwrap();
            p.ensure_data_dirs().unwrap();
            p.check_same_volume().unwrap();
        }
        for dir in [
            p.app_dir.join("run"),
            p.data_root.join("pool/tools"),
            p.data_root.join("trash/blobs"),
        ] {
            assert!(dir.is_dir());
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                assert_eq!(dir.metadata().unwrap().permissions().mode() & 0o777, 0o700);
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn refuses_redirected_subtree_before_creating_children() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("data");
        let outside = temp.path().join("outside");
        fs::create_dir(&data).unwrap();
        fs::create_dir(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, data.join("pool")).unwrap();
        let p = FsPaths::from_roots(temp.path().join("app"), data);
        assert!(p.ensure_data_dirs().is_err());
        assert!(!outside.join("assets").exists());
    }
}
