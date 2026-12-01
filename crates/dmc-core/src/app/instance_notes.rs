//! Bound reads and optimistic, snapshot-backed updates of formal instance project notes.

use std::fs::File;
use std::io::{self, Read, Write};
use std::path::Path;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{m2_content::m2_blocking, AppCore};
use crate::content::{Change, Replacement};
use crate::security::{RedactionExit::ToolResult, Redactor};
use crate::storage::dir_handle::{BoundDir, BoundTarget};
use crate::storage::{compute_toml_fingerprint, WORKSPACE_MAX_TEXT_BYTES};
use crate::{DmcError, DmcResult, ErrorCode};

const NOTES: &str = ".dmc/PROJECT.md";

/// Redacted project notes with the byte length and fingerprint of the entire original file.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct InstanceNotesRead {
    /// UTF-8 preview, limited after redaction on a character boundary.
    pub content: String,
    /// Number of raw bytes read from disk.
    pub total_bytes: u64,
    /// The raw document or the redacted preview exceeded the requested budget.
    pub truncated: bool,
    /// Digest of the full raw document. Absent for a missing document.
    pub sha256: Option<String>,
    /// The full sanitized document differs from the original bytes.
    pub contains_redactions: bool,
}

/// Snapshot and revisions identifying a successfully committed file transaction.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct MutationReceipt {
    /// Revision observed under the instance lock.
    pub before_rev: u64,
    /// Revision following publication.
    pub after_rev: u64,
    /// Recovery snapshot taken immediately before a change. Absent for a no-op.
    pub snapshot_id: Option<String>,
    /// Changed player files, relative to the instance.
    pub changed_files: Vec<String>,
}

impl AppCore {
    /// Read and redact the complete source before clipping its preview.
    pub async fn read_instance_notes_checked(
        &self,
        instance_id: &str,
        max_bytes: usize,
    ) -> DmcResult<InstanceNotesRead> {
        let (core, id) = (self.clone(), instance_id.to_owned());
        m2_blocking(move || {
            let root = core.m2_bound_root(&id)?;
            match existing_target(&root)?
                .map(|target| target.open())
                .transpose()?
                .flatten()
            {
                Some((file, _)) => read_notes(file, core.redactor(), max_bytes),
                None => Ok(InstanceNotesRead {
                    content: String::new(),
                    total_bytes: 0,
                    truncated: false,
                    sha256: None,
                    contains_redactions: false,
                }),
            }
        })
        .await
    }

    /// Compare the full raw digest under the instance lock, then save or delete the notes.
    /// A missing expected digest means the caller observed a missing file (create-if-absent).
    pub async fn write_instance_notes_transactional(
        &self,
        instance_id: &str,
        content_or_delete: Option<&str>,
        expected_sha256: Option<&str>,
        reason: &str,
    ) -> DmcResult<MutationReceipt> {
        let content = content_or_delete.map(|s| self.redactor().redact_for_exit(ToolResult, s));
        if content
            .as_ref()
            .is_some_and(|s| s.len() as u64 > WORKSPACE_MAX_TEXT_BYTES)
        {
            return Err(DmcError::invalid_params(
                "Project notes exceed the workspace text budget",
            ));
        }
        let reason = format!(
            "instance_notes:{}",
            self.redactor().redact_for_exit(ToolResult, reason)
        );
        let expected = expected_sha256.map(str::to_owned);
        self.with_m2_write_bound(instance_id, move |ctx, bound| {
            let old = existing_target(bound)?
                .map(|target| target.sha())
                .transpose()?
                .flatten();
            if old != expected {
                return Err(DmcError::new(
                    ErrorCode::CloneBaseConflict,
                    "Project notes changed since they were read",
                ));
            }
            let change = Change {
                rel: NOTES.into(),
                old,
                new: content.map(|s| Replacement::Bytes(s.into_bytes())),
                remote: None,
            };
            let result =
                ctx.commit_bound(bound, None, &reason, vec![change], Default::default())?;
            Ok(MutationReceipt {
                before_rev: result.mutation_rev - u64::from(result.pre_snapshot_id.is_some()),
                after_rev: result.mutation_rev,
                snapshot_id: result.pre_snapshot_id,
                changed_files: result.changed_paths,
            })
        })
        .await
    }
}

fn existing_target(root: &BoundDir) -> DmcResult<Option<BoundTarget>> {
    match root.target(Path::new(NOTES), false) {
        Ok(target) => Ok(Some(target)),
        Err(err) if err.code == ErrorCode::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

fn read_notes(mut file: File, redactor: &Redactor, max: usize) -> DmcResult<InstanceNotesRead> {
    // For ordinary editable notes, retain the full UTF-8 source so long Markdown lines survive.
    let mut raw = Vec::new();
    (&mut file)
        .take(WORKSPACE_MAX_TEXT_BYTES + 1)
        .read_to_end(&mut raw)?;
    if raw.len() as u64 <= WORKSPACE_MAX_TEXT_BYTES {
        let sha = compute_toml_fingerprint(&raw);
        let source = String::from_utf8_lossy(&raw);
        let safe = redactor.redact_for_exit_cow(ToolResult, &source);
        return Ok(InstanceNotesRead {
            content: safe[..safe.floor_char_boundary(max.min(safe.len()))].to_owned(),
            total_bytes: raw.len() as u64,
            truncated: raw.len() > max || safe.len() > max,
            sha256: Some(sha),
            contains_redactions: safe.as_bytes() != raw,
        });
    }

    // An externally created oversized file still needs a complete digest and redaction flag.
    // Hash the same bytes the streaming redactor consumes, retaining only its bounded preview.
    let mut input = HashingReader {
        inner: raw.as_slice().chain(file),
        sha: Sha256::new(),
        bytes: 0,
    };
    let mut output = NotesPreview {
        prefix: Vec::new(),
        max,
        sha: Sha256::new(),
        bytes: 0,
    };
    redactor.redact_stream(&mut input, &mut output)?;
    let digest = input.sha.finalize();
    let valid_prefix =
        std::str::from_utf8(&output.prefix).map_or_else(|e| e.valid_up_to(), str::len);
    output.prefix.truncate(valid_prefix);
    Ok(InstanceNotesRead {
        content: String::from_utf8(output.prefix).expect("validated prefix"),
        total_bytes: input.bytes,
        truncated: input.bytes > max as u64 || output.bytes > max as u64,
        contains_redactions: digest != output.sha.finalize(),
        sha256: Some(hex::encode(digest)),
    })
}

struct HashingReader<R> {
    inner: R,
    sha: Sha256,
    bytes: u64,
}

impl<R: Read> Read for HashingReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let count = self.inner.read(buf)?;
        self.sha.update(&buf[..count]);
        self.bytes += count as u64;
        Ok(count)
    }
}

struct NotesPreview {
    prefix: Vec<u8>,
    max: usize,
    sha: Sha256,
    bytes: u64,
}

impl Write for NotesPreview {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let keep = buf.len().min(self.max - self.prefix.len());
        self.prefix.extend_from_slice(&buf[..keep]);
        self.sha.update(buf);
        self.bytes += buf.len() as u64;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests;
