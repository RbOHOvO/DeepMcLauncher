//! Application-owned paths. The selected data root is a directory dedicated to DMC.
#[cfg(windows)]
use std::fs::OpenOptions;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

use directories::BaseDirs;
#[cfg(windows)]
use uuid::Uuid;

use super::metadata_dir::MetadataDir;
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

pub(super) fn sync_dir(path: &Path) -> DmcResult<()> {
    #[cfg(unix)]
    File::open(path)?.sync_all()?;
    #[cfg(windows)]
    let _ = path; // Win32 lacks a general unprivileged directory fsync.
    Ok(())
}

// O_NOFOLLOW differs between the supported Unix targets.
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

#[cfg(test)]
#[path = "tests/paths.rs"]
mod tests;
