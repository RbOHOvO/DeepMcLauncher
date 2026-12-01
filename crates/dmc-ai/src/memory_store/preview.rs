//! Stream notes from regular file handles, hashing the full source and bounding only the safe preview.

use std::io::{self, Read, Write};

use dmc_core::app::InstanceNotesRead;
use dmc_core::storage::{open_regular_file_nofollow, validate_id};
use dmc_core::{AppCore, DmcError, DmcResult, ErrorCode};
use sha2::{Digest, Sha256};

use super::{
    contains_marker, global_memory_path, GLOBAL_MEMORY_MAX_BYTES, INSTANCE_NOTES_MAX_BYTES,
};
use crate::bound_io::BoundDir;

pub(crate) fn read_global_memory(core: &AppCore) -> DmcResult<InstanceNotesRead> {
    let path = global_memory_path(core.paths()?)?;
    let file = open_regular_file_nofollow(&path).map(|(file, _)| file);
    read_stream(core, file, GLOBAL_MEMORY_MAX_BYTES)
}

pub(crate) fn read_project_stream(core: &AppCore, id: &str) -> DmcResult<InstanceNotesRead> {
    validate_id(id)?;
    let root = &core.paths()?.data_root;
    let file = (|| {
        BoundDir::open(root)?
            .child("instances", false)?
            .child(id, false)?
            .child(".dmc", false)?
            .open_file("PROJECT.md")
    })()
    .map_err(|e: io::Error| {
        if e.kind() == io::ErrorKind::NotFound {
            DmcError::from(e)
        } else {
            DmcError::sandbox_violation("无法安全打开版本笔记。")
        }
    });
    read_stream(core, file, INSTANCE_NOTES_MAX_BYTES)
}

fn read_stream(
    core: &AppCore,
    file: DmcResult<std::fs::File>,
    limit: usize,
) -> DmcResult<InstanceNotesRead> {
    let file = match file {
        Ok(file) => file,
        Err(err) if err.code == ErrorCode::NotFound => {
            return Ok(InstanceNotesRead {
                content: String::new(),
                sha256: None,
                total_bytes: 0,
                truncated: false,
                contains_redactions: false,
            })
        }
        Err(err) => return Err(err),
    };
    let mut raw = HashingReader {
        file,
        bytes: 0,
        hash: Sha256::new(),
    };
    let mut safe = Preview {
        limit,
        ..Default::default()
    };
    core.redactor().redact_stream(&mut raw, &mut safe)?;
    let digest = raw.hash.finalize();
    let valid = std::str::from_utf8(&safe.prefix).map_or_else(|e| e.valid_up_to(), str::len);
    safe.prefix.truncate(valid);
    let content = String::from_utf8(safe.prefix).expect("valid UTF-8 prefix");
    Ok(InstanceNotesRead {
        total_bytes: raw.bytes,
        sha256: Some(hex::encode(digest)),
        truncated: raw.bytes > limit as u64 || safe.bytes > limit as u64,
        contains_redactions: digest != safe.hash.finalize() || safe.has_marker,
        content,
    })
}

struct HashingReader<R> {
    file: R,
    bytes: u64,
    hash: Sha256,
}

impl<R: Read> Read for HashingReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.file.read(buf)?;
        self.bytes += n as u64;
        self.hash.update(&buf[..n]);
        Ok(n)
    }
}

#[derive(Default)]
struct Preview {
    limit: usize,
    has_marker: bool,
    prefix: Vec<u8>,
    bytes: u64,
    hash: Sha256,
}

impl Write for Preview {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        // redact_stream writes complete UTF-8 lines (or an oversized-line marker).
        self.has_marker |= std::str::from_utf8(buf).is_ok_and(contains_marker);
        let keep = buf.len().min(self.limit - self.prefix.len());
        self.prefix.extend_from_slice(&buf[..keep]);
        self.bytes += buf.len() as u64;
        self.hash.update(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
