//! Identify an opened preset file across in-place edits and atomic replacements.

use std::{fs::File, time::SystemTime};

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Stamp {
    identity: (u64, u64),
    len: u64,
    modified: SystemTime,
    #[cfg(unix)]
    changed: (i64, i64),
    #[cfg(windows)]
    changed: i64,
}

impl Stamp {
    // Filesystems without reliable handle metadata still support uncached reads.
    pub fn read(file: &File) -> Option<Self> {
        let meta = file.metadata().ok()?;
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Some(Self {
            #[cfg(unix)]
            identity: (meta.dev(), meta.ino()),
            #[cfg(windows)]
            identity: crate::file_identity::identity(file).ok()?,
            len: meta.len(),
            modified: meta.modified().ok()?,
            #[cfg(unix)]
            changed: (meta.ctime(), meta.ctime_nsec()),
            #[cfg(windows)]
            changed: super::windows::change_time(file)?,
        })
    }
}
