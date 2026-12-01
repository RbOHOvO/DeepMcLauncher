//! 正式实例沙盒工作区读写接口、事务辅助与私有备份路径校验。

use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use super::super::{m2_content::m2_blocking, AppCore};
use crate::content::{checked_path, Change, Mutation, Replacement};
use crate::error::{DmcError, DmcResult};
use crate::security::{resolve_in_sandbox, sandbox::sandbox_relative};
use crate::storage::dir_handle::BoundDir;
use crate::storage::{
    compute_toml_fingerprint, workspace::replace_unique_text, PendingOpJournal, WorkspaceEntry,
    WorkspaceSearchHit, WorkspaceStore, WorkspaceWriteOutcome, WORKSPACE_MAX_TEXT_BYTES,
};
use crate::types::SandboxAccessMode;

impl AppCore {
    /// 列出沙盒内允许访问的目录项。
    pub async fn workspace_list(&self, id: &str, rel_path: &str) -> DmcResult<Vec<WorkspaceEntry>> {
        let (core, id, rel_path) = (self.clone(), id.to_owned(), rel_path.to_owned());
        m2_blocking(move || {
            WorkspaceStore::from_bound(core.m2_bound_root(&id)?).list_dir(&rel_path)
        })
        .await
    }

    /// 读取并脱敏返回沙盒中指定的文本行段。
    pub async fn workspace_read(
        &self,
        id: &str,
        rel_path: &str,
        offset_line: usize,
        limit_lines: usize,
        max_bytes: Option<u64>,
    ) -> DmcResult<String> {
        let (core, id, rel_path) = (self.clone(), id.to_owned(), rel_path.to_owned());
        m2_blocking(move || {
            let store = WorkspaceStore::from_bound(core.m2_bound_root(&id)?);
            store.with_redactor(core.redactor()).read_text(
                &rel_path,
                offset_line,
                limit_lines,
                max_bytes,
            )
        })
        .await
    }

    /// 在正式实例写事务中创建或替换沙盒文本，提交后推进修订号。
    pub async fn workspace_write(
        &self,
        id: &str,
        rel_path: &str,
        text: &str,
    ) -> DmcResult<WorkspaceWriteOutcome> {
        self.workspace_write_checked(id, rel_path, text, None, false)
            .await
    }

    /// Compare against the current file under the instance write lock before committing.
    pub async fn workspace_write_checked(
        &self,
        id: &str,
        rel_path: &str,
        text: &str,
        expected_sha256: Option<&str>,
        expected_absent: bool,
    ) -> DmcResult<WorkspaceWriteOutcome> {
        if expected_sha256.is_some_and(|sha| {
            expected_absent || sha.len() != 64 || !sha.bytes().all(|b| b.is_ascii_hexdigit())
        }) {
            return Err(DmcError::invalid_params(
                "Invalid workspace write precondition",
            ));
        }
        let expected = expected_sha256.map(str::to_ascii_lowercase);
        let (rel, bytes) = (rel_path.to_owned(), text.as_bytes().to_vec());
        self.with_m2_write_bound(id, move |ctx, bound| {
            let before = workspace_sha(bound, &rel)?;
            if (expected_absent && before.is_some()) || (expected.is_some() && expected != before) {
                return Err(DmcError::conflict(
                    "Workspace file has changed since it was read",
                ));
            }
            workspace_replace(ctx, bound, "workspace_write", rel, before, bytes)
        })
        .await
    }

    /// 在正式实例写事务中编辑唯一字面匹配，提交后推进修订号。
    pub async fn workspace_edit(
        &self,
        id: &str,
        rel_path: &str,
        old: &str,
        new: &str,
    ) -> DmcResult<WorkspaceWriteOutcome> {
        let (rel, old, new) = (rel_path.to_owned(), old.to_owned(), new.to_owned());
        self.with_m2_write_bound(id, move |ctx, bound| {
            let before = workspace_sha(bound, &rel)?;
            let text = WorkspaceStore::from_bound(bound.try_clone()?).read_text(
                &rel,
                0,
                usize::MAX,
                None,
            )?;
            let updated = replace_unique_text(&text, &old, &new)?;
            if before.as_deref() != Some(&compute_toml_fingerprint(text.as_bytes())) {
                return Err(DmcError::instance_busy(
                    "Workspace text changed during edit preparation",
                ));
            }
            workspace_replace(
                ctx,
                bound,
                "workspace_edit",
                rel,
                before,
                updated.into_bytes(),
            )
        })
        .await
    }

    /// 在正式实例写事务中删除一个沙盒文件，提交后推进修订号。
    pub async fn workspace_delete(&self, id: &str, rel_path: &str) -> DmcResult<()> {
        let rel = rel_path.to_owned();
        self.with_m2_write_bound(id, move |ctx, bound| {
            let old = workspace_sha(bound, &rel)?;
            if old.is_none() {
                return Err(DmcError::not_found("Workspace file does not exist"));
            }
            ctx.commit_bound(
                bound,
                None,
                "workspace_delete",
                vec![Change {
                    rel,
                    old,
                    new: None,
                    remote: None,
                }],
                Default::default(),
            )?;
            Ok(())
        })
        .await
    }

    /// 在沙盒目录递归查找文本，并脱敏返回匹配行。
    pub async fn workspace_search(
        &self,
        id: &str,
        rel_path: &str,
        query: &str,
        case_insensitive: bool,
        max_files: usize,
        max_hits: usize,
    ) -> DmcResult<Vec<WorkspaceSearchHit>> {
        let (core, id, rel, query) = (
            self.clone(),
            id.to_owned(),
            rel_path.to_owned(),
            query.to_owned(),
        );
        m2_blocking(move || {
            let store = WorkspaceStore::from_bound(core.m2_bound_root(&id)?);
            store.with_redactor(core.redactor()).search_text(
                &rel,
                &query,
                case_insensitive,
                max_files,
                max_hits,
            )
        })
        .await
    }
}

/// 校验玩家路径并读取当前文件指纹。
fn workspace_sha(root: &BoundDir, rel: &str) -> DmcResult<Option<String>> {
    let path = sandbox_relative(Path::new(rel), SandboxAccessMode::PlayerContent)?;
    match root.target(&path, false) {
        Ok(target) => target.sha(),
        Err(err) if err.code == crate::ErrorCode::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

/// 把工作区内容写入统一的快照与修订号事务。
fn workspace_replace(
    ctx: Mutation<'_>,
    bound: &BoundDir,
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
    ctx.commit_bound(
        bound,
        None,
        kind,
        vec![Change {
            rel,
            old: before.clone(),
            new: Some(Replacement::Bytes(bytes)),
            remote: None,
        }],
        Default::default(),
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{storage::FsPaths, GameSpec, InstanceConfig, LoaderKind};

    #[tokio::test]
    async fn lf_multiline_edit_preserves_crlf_and_requires_a_unique_match() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("data");
        let core = AppCore::open(FsPaths::from_roots(temp.path().join("app"), &data)).unwrap();
        let config = InstanceConfig::new(
            "pack",
            "Pack",
            "2026-01-01",
            GameSpec {
                mc_version: "1.20.1".into(),
                loader: LoaderKind::Vanilla,
                loader_version: String::new(),
            },
        );
        core.create_instance(&config).await.unwrap();
        let rel = "config/settings.txt";
        let path = data.join("instances/pack").join(rel);
        core.workspace_write("pack", rel, "before\r\na\r\nb\r\nafter\r\n")
            .await
            .unwrap();
        core.workspace_edit("pack", rel, "a\nb", "x\ny\nx\ny")
            .await
            .unwrap();
        let expected = b"before\r\nx\r\ny\r\nx\r\ny\r\nafter\r\n";
        assert_eq!(std::fs::read(&path).unwrap(), expected);
        assert!(core
            .workspace_edit("pack", rel, "x\ny", "oops")
            .await
            .is_err());
        assert_eq!(std::fs::read(path).unwrap(), expected);
        assert!(replace_unique_text("a\r\nb\nmixed", "a\nb", "x").is_err());
    }
}
