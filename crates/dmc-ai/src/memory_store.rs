//! 跨会话全局偏好记忆（`<AppDir>/ai_memory.md`）与单版本笔记（`.dmc/PROJECT.md`）安全读写。

mod preview;
pub(crate) use preview::{read_global_memory, read_project_stream};

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use dmc_core::app::{InstanceNotesRead, MutationReceipt};
use dmc_core::security::{resolve_in_sandbox, RedactionExit, Redactor};
use dmc_core::storage::{
    compute_toml_fingerprint, open_regular_file_nofollow, FsPaths, WORKSPACE_MAX_TEXT_BYTES,
};
use dmc_core::{AppCore, DmcError, DmcResult, ErrorCode, SandboxAccessMode};
use sha2::{Digest, Sha256};
use ulid::Ulid;

/// 全局偏好记忆单文件字节上限（16 KiB）。
pub const GLOBAL_MEMORY_MAX_BYTES: usize = 16 * 1024;
/// 单版本笔记 `.dmc/PROJECT.md` 单文件字节上限（32 KiB）。
pub const INSTANCE_NOTES_MAX_BYTES: usize = 32 * 1024;
const GLOBAL_MEMORY_FILE: &str = "ai_memory.md";
/// Snapshot-relative path returned in a committed note receipt.
pub(crate) const INSTANCE_NOTES_REL: &str = ".dmc/PROJECT.md";

// AppCore holds the cross-process AppDir lock. Serialize global read/merge/replace within it.
static GLOBAL_WRITER: Mutex<()> = Mutex::new(());

pub(crate) async fn read_instance_notes(core: &AppCore, id: &str) -> DmcResult<InstanceNotesRead> {
    // Core flags new redactions throughout the file. Check existing placeholders throughout
    // editable documents as well, then trim only the UI/tool preview.
    let mut note = core
        .read_instance_notes_checked(id, WORKSPACE_MAX_TEXT_BYTES as usize)
        .await?;
    note.contains_redactions |= contains_marker(&note.content);
    if note.total_bytes > WORKSPACE_MAX_TEXT_BYTES && !note.contains_redactions {
        // Core detects new redactions everywhere. An old marker can be beyond even its editable
        // document budget. Bind the supplementary scan to the exact bytes of this observation.
        let (core, id) = (core.clone(), id.to_owned());
        let scanned = crate::blocking::run(move || read_project_stream(&core, &id)).await?;
        if scanned.sha256 != note.sha256 {
            return Err(DmcError::new(
                ErrorCode::CloneBaseConflict,
                "版本笔记在读取过程中已更改。",
            ));
        }
        note.contains_redactions = scanned.contains_redactions;
    }
    note.truncated |= note.total_bytes > INSTANCE_NOTES_MAX_BYTES as u64
        || note.content.len() > INSTANCE_NOTES_MAX_BYTES;
    let keep = note
        .content
        .floor_char_boundary(INSTANCE_NOTES_MAX_BYTES.min(note.content.len()));
    note.content.truncate(keep);
    Ok(note)
}

fn contains_marker(text: &str) -> bool {
    text.contains("<USER_HOME>") || text.contains("<REDACTED:")
}

/// Incomplete and masked previews need an explicit full-document precondition.
pub(crate) fn require_editable(note: &InstanceNotesRead) -> DmcResult<()> {
    if note.truncated || note.contains_redactions {
        return Err(DmcError::new(
            ErrorCode::CloneBaseConflict,
            "笔记预览已截断或包含脱敏标记，无法根据预览覆盖原文。",
        ));
    }
    Ok(())
}

pub(crate) struct SavedNote {
    pub bytes: usize,
    pub sha256: Option<String>,
}

impl SavedNote {
    fn from_content(safe: &str) -> Self {
        Self {
            bytes: safe.len(),
            sha256: (!safe.is_empty()).then(|| compute_toml_fingerprint(safe.as_bytes())),
        }
    }
}

pub(crate) async fn write_instance_notes(
    core: &AppCore,
    id: &str,
    content: &str,
    expected: Option<&str>,
    reason: &str,
) -> DmcResult<(MutationReceipt, SavedNote)> {
    // Hash the bytes as the core writes them, including its mandatory final redaction pass.
    let safe = core
        .redactor()
        .redact_for_exit_cow(RedactionExit::ToolResult, content);
    if safe.len() > INSTANCE_NOTES_MAX_BYTES {
        return Err(DmcError::invalid_params("脱敏后的版本笔记超出字节上限。"));
    }
    let committed = core
        .write_instance_notes_transactional(
            id,
            (!content.is_empty()).then_some(content),
            expected,
            reason,
        )
        .await?;
    Ok((committed, SavedNote::from_content(&safe)))
}

/// Read, check the caller's precondition and update global memory in one writer section.
pub(crate) fn update_global_memory(
    core: &AppCore,
    update: impl FnOnce(&InstanceNotesRead) -> DmcResult<String>,
) -> DmcResult<SavedNote> {
    let _guard = GLOBAL_WRITER
        .lock()
        .map_err(|_| DmcError::internal("全局记忆写锁不可用。"))?;
    let before = read_global_memory(core)?;
    let merged = update(&before)?;
    let safe = core
        .redactor()
        .redact_for_exit_cow(RedactionExit::ToolResult, &merged);
    if safe.len() > GLOBAL_MEMORY_MAX_BYTES {
        return Err(DmcError::invalid_params("脱敏后的全局记忆超出字节上限。"));
    }
    let path = global_memory_path(core.paths()?)?;
    write_atomic_markdown(&path, &safe, before.sha256.as_deref())?;
    Ok(SavedNote::from_content(&safe))
}

/// 按 `append` 或 `replace` 模式合成待写入的 Markdown 内容并校验字节上限。
pub(crate) fn merge_memory_content(
    existing: &str,
    mode: &str,
    incoming: &str,
    max_bytes: usize,
    redactor: &Redactor,
) -> DmcResult<String> {
    let safe = redactor.redact_for_exit_cow(RedactionExit::ToolResult, incoming);
    let incoming = safe.trim();
    let mut merged = match mode {
        "replace" => incoming.to_owned(),
        "append" => {
            if incoming.is_empty() {
                return Err(DmcError::invalid_params("追加记忆内容不能为空。"));
            }
            if existing.lines().any(|line| line.trim() == incoming) {
                return Ok(existing.to_owned());
            }
            let mut body = existing.to_owned();
            if !body.is_empty() && !body.ends_with('\n') {
                body.push('\n');
            }
            body.push_str(incoming);
            body
        }
        _ => return Err(DmcError::invalid_params("mode 必须为 append 或 replace。")),
    };
    if merged.len() > max_bytes {
        return Err(DmcError::invalid_params(format!(
            "记忆内容超过上限（{} 字节，上限 {} 字节），请先用 replace 精简旧条目。",
            merged.len(),
            max_bytes
        )));
    }
    if !merged.is_empty() && merged.len() < max_bytes {
        merged.push('\n');
    }
    Ok(merged)
}

fn global_memory_path(paths: &FsPaths) -> DmcResult<PathBuf> {
    let physical = resolve_in_sandbox(
        &paths.app_dir,
        GLOBAL_MEMORY_FILE,
        SandboxAccessMode::CoreInternal,
    )?;
    if paths.app_dir.canonicalize()?.join(GLOBAL_MEMORY_FILE) != physical {
        return Err(DmcError::sandbox_violation(
            "全局记忆路径包含符号链接别名。",
        ));
    }
    Ok(physical)
}

fn ensure_global_digest(path: &Path, expected: Option<&str>) -> DmcResult<()> {
    let digest = match open_regular_file_nofollow(path) {
        Ok((mut file, _)) => {
            let mut sha = Sha256::new();
            io::copy(&mut file, &mut sha)?;
            Some(hex::encode(sha.finalize()))
        }
        Err(err) if err.code == ErrorCode::NotFound => None,
        Err(err) => return Err(err),
    };
    if digest.as_deref() != expected {
        return Err(DmcError::new(
            ErrorCode::CloneBaseConflict,
            "全局记忆在保存过程中已更改。",
        ));
    }
    Ok(())
}

fn write_atomic_markdown(path: &Path, content: &str, expected: Option<&str>) -> DmcResult<()> {
    if content.is_empty() {
        ensure_global_digest(path, expected)?;
        if expected.is_none() {
            return Ok(());
        }
        match fs::remove_file(path) {
            Ok(()) => return Ok(()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(err) => return Err(err.into()),
        }
    }
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    let temp = path.with_file_name(format!(".mem-{}.tmp", Ulid::new()));
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let write_res = (|| -> io::Result<()> {
        let mut file = options.open(&temp)?;
        file.write_all(content.as_bytes())?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&temp);
        return Err(err.into());
    }
    // The user can edit this Markdown file outside the launcher. Recheck after staging,
    // and use exclusive publication for a new file so it cannot replace a racing create.
    let published = ensure_global_digest(path, expected).and_then(|()| {
        if expected.is_none() {
            crate::diary::publish_new_diary_file(&temp, path)
        } else {
            fs::rename(&temp, path).map_err(Into::into)
        }
    });
    if let Err(err) = published {
        let _ = fs::remove_file(&temp);
        return Err(err);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
