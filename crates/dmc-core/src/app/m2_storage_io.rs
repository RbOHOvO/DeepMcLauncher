//! 工作区事务及实例私有备份路径的辅助校验。

use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use crate::content::{checked_path, existing_sha, Change, Mutation, Replacement};
use crate::error::{DmcError, DmcResult};
use crate::security::resolve_in_sandbox;
use crate::storage::{
    compute_toml_fingerprint, PendingOpJournal, WorkspaceWriteOutcome, WORKSPACE_MAX_TEXT_BYTES,
};
use crate::types::SandboxAccessMode;

/// 校验玩家路径并读取当前文件指纹。
pub(super) fn workspace_sha(root: &Path, rel: &str) -> DmcResult<Option<String>> {
    resolve_in_sandbox(root, rel, SandboxAccessMode::PlayerContent)?;
    existing_sha(root, rel)
}

/// 把工作区内容写入统一的快照与修订号事务。
pub(super) fn workspace_replace(
    ctx: Mutation<'_>,
    kind: &str,
    rel: String,
    before: Option<String>,
    bytes: Vec<u8>,
) -> DmcResult<WorkspaceWriteOutcome> {
    if bytes.len() as u64 > WORKSPACE_MAX_TEXT_BYTES {
        return Err(DmcError::invalid_params(
            "Workspace content exceeds its text limit",
        ));
    }
    let after_sha256 = compute_toml_fingerprint(&bytes);
    ctx.commit(
        kind,
        vec![Change {
            rel,
            old: before.clone(),
            new: Some(Replacement::Bytes(bytes)),
            remote: None,
        }],
    )?;
    Ok(WorkspaceWriteOutcome {
        before_sha256: before,
        after_sha256,
    })
}

/// 读取旧版实例配置日志引用的快照 ID。
pub(super) fn legacy_pending_snapshot(root: &Path) -> DmcResult<Option<String>> {
    let path = checked_path(root, ".dmc/pending_op.json")?;
    let mut bytes = Vec::new();
    match File::open(path) {
        Ok(file) => {
            file.take(1024 * 1024 + 1).read_to_end(&mut bytes)?;
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err.into()),
    }
    Ok(serde_json::from_slice::<PendingOpJournal>(&bytes)
        .ok()
        .filter(|log| log.op_kind == "save_instance_config")
        .map(|log| log.pre_snapshot_id))
}

/// 确认备份位于当前实例自己的备份目录中。
pub(super) fn instance_backup(root: &Path, input: &Path) -> DmcResult<PathBuf> {
    let name = input
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| name.ends_with(".zip") && !name.contains(['/', '\\']))
        .ok_or_else(|| DmcError::invalid_params("Invalid save backup filename"))?;
    let rel = format!(".dmc/save_backups/{name}");
    let path = resolve_in_sandbox(root, &rel, SandboxAccessMode::CoreInternal)?;
    let lexical = root.join(rel);
    if path != lexical || (input != Path::new(name) && input != lexical) {
        return Err(DmcError::sandbox_violation(
            "Backup must be in this instance's backup directory",
        ));
    }
    Ok(path)
}
