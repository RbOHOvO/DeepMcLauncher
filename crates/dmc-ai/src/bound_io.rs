//! Open untrusted descendants relative to a live, no-follow directory handle on each platform.

use std::{fs::File, io, path::Path};

#[cfg(unix)]
#[path = "bound_io/unix.rs"]
mod platform;
#[cfg(windows)]
#[path = "bound_io/windows.rs"]
mod platform;

pub(crate) struct BoundDir(File);

impl BoundDir {
    pub(crate) fn open(root: &Path) -> io::Result<Self> {
        platform::open_root(root).map(Self)
    }

    pub(crate) fn child(&self, name: &str, create: bool) -> io::Result<Self> {
        platform::child(&self.0, component(name)?, true, create).map(Self)
    }

    pub(crate) fn open_file(&self, name: &str) -> io::Result<File> {
        platform::child(&self.0, component(name)?, false, false)
    }

    pub(crate) fn publish_new(&self, name: &str, bytes: &[u8]) -> io::Result<bool> {
        let temp = format!(".img-{}.tmp", ulid::Ulid::new());
        platform::publish_new(&self.0, &temp, component(name)?, bytes)
    }
}

fn component(name: &str) -> io::Result<&str> {
    if matches!(name, "" | "." | "..") || name.contains(['/', '\\', ':', '\0']) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected a single filename",
        ));
    }
    Ok(name)
}
