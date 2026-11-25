//! Unix（macOS / Linux）当前用户私有凭据文件创建与 `0600` 权限强校验。
//!
//! 每次读取 `credentials.key` 与 `credentials.enc` 前均通过 `lstat` + `O_NOFOLLOW` + 打开句柄 `fstat`
//! 双重核验属主 UID、`mode & 0o077 == 0` 以及 `(dev, ino)` 一致性；若权限被放宽立即拒读并提示 `chmod 600`。

use std::fs::{self, File};
use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;

use super::private_io_error;
use crate::error::{DmcError, DmcResult};

pub(super) fn prepare_app_dir(path: &Path) -> DmcResult<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    builder.mode(0o700).create(path)?;
    let dir = File::options()
        .read(true)
        .custom_flags(PRIVATE_READ_FLAGS)
        .open(path)
        .map_err(|_| {
            DmcError::credentials_insecure("Cannot open the private credential directory")
        })?;
    let meta = dir.metadata()?;
    if !meta.is_dir() || meta.uid() != effective_user() {
        return Err(DmcError::credentials_insecure(
            "Expected a directory owned by the current user",
        ));
    }
    dir.set_permissions(fs::Permissions::from_mode(0o700))?;
    Ok(())
}

fn effective_user() -> u32 {
    unsafe extern "C" {
        fn geteuid() -> u32;
    }
    // POSIX geteuid takes no arguments and always succeeds.
    unsafe { geteuid() }
}

pub(super) fn create_private(path: &Path) -> io::Result<File> {
    let file = File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    // A restrictive umask can remove owner permissions at creation. Restore the exact private
    // mode on the new descriptor before publishing any bytes.
    file.set_permissions(fs::Permissions::from_mode(0o600))?;
    Ok(file)
}

// O_NOFOLLOW | O_NONBLOCK. Linux defines these in architecture-specific UAPI headers.
#[cfg(target_os = "macos")]
const PRIVATE_READ_FLAGS: i32 = 0x100 | 4;
#[cfg(target_os = "linux")]
const PRIVATE_READ_FLAGS: i32 = {
    let nofollow = if cfg!(any(
        target_arch = "arm",
        target_arch = "aarch64",
        target_arch = "powerpc",
        target_arch = "powerpc64"
    )) {
        0x8000
    } else {
        0x20000
    };
    let nonblock = if cfg!(any(
        target_arch = "mips",
        target_arch = "mips64",
        target_arch = "mips32r6",
        target_arch = "mips64r6"
    )) {
        0x80
    } else if cfg!(any(target_arch = "sparc", target_arch = "sparc64")) {
        0x4000
    } else {
        0x800
    };
    nofollow | nonblock
};

pub(super) fn open_private(path: &Path) -> DmcResult<File> {
    let owner = effective_user();
    let valid =
        |meta: &fs::Metadata| meta.is_file() && meta.uid() == owner && meta.mode() & 0o077 == 0;
    let insecure = || {
        DmcError::credentials_insecure("Expected a private regular file owned by the current user")
            .with_hint("Restore ownership and use chmod 600 on the credential file.")
    };
    let before = fs::symlink_metadata(path)?;
    if !valid(&before) {
        return Err(insecure());
    }
    let file = File::options()
        .read(true)
        .custom_flags(PRIVATE_READ_FLAGS)
        .open(path)
        .map_err(private_io_error)?;
    let opened = file.metadata()?;
    if !valid(&opened) || (before.dev(), before.ino()) != (opened.dev(), opened.ino()) {
        return Err(insecure());
    }
    Ok(file)
}
