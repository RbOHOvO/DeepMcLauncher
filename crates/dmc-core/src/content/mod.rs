//! 模组体检、中文搜索、0 AI 模组维护与离线崩溃诊断模块总入口（M2 里程碑）。
//!
//! 严格遵守 INV-01 零 AI 依赖红线：提供 3 层防解压炸弹 Jar-in-Jar 关系图体检（`inspector`）、
//! 15 条 PCL2 级离线崩溃诊断与全文件脱敏黄金四件套 ZIP 导出（`crash`），以及
//! SQLite `trigram` 0ms 中文搜 Mod、Modrinth 聚合与 0 AI 补前置/批量更新。

/// 离线崩溃诊断与脱敏导出。
pub mod crash;
/// 模组关系图与套娃体检。
pub mod inspector;
/// 模组文件维护和确定性安装。
pub mod mods;
mod mods_resolver;
/// 中文词典与 Modrinth 聚合市场。
pub mod search;

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use ulid::Ulid;

use crate::error::{DmcError, DmcResult};
use crate::storage::{
    clear_pending_op, compute_toml_fingerprint, sha256_file_sync, validate_id, write_pending_op,
    AppDb, PendingOpItem, PendingOpJournal, SnapshotManager, SnapshotManifest, TrashStore,
};
use crate::types::InstanceConfig;

use self::mods::ModMutationResult;
use crate::security::resolve_in_sandbox;
use crate::types::SandboxAccessMode;

const INSTANCE: &str = "instance.toml";

pub(crate) struct Mutation<'a> {
    pub(crate) root: &'a Path,
    pub(crate) id: &'a str,
    pub(crate) snapshots: &'a SnapshotManager,
    pub(crate) trash: &'a TrashStore,
    pub(crate) db: &'a AppDb,
}

pub(crate) struct Change {
    pub(crate) rel: String,
    pub(crate) old: Option<String>,
    pub(crate) new: Option<Replacement>,
    // 外层有值表示旧文件有远端来源，内层记录经验证的地址。
    pub(crate) remote: Option<Option<String>>,
}

pub(crate) enum Replacement {
    Bytes(Vec<u8>),
    File(PathBuf, String),
    Rename(String, String),
}

impl Replacement {
    fn sha(&self) -> String {
        match self {
            Self::Bytes(data) => compute_toml_fingerprint(data),
            Self::File(_, sha) | Self::Rename(_, sha) => sha.clone(),
        }
    }
}

impl Mutation<'_> {
    pub(crate) fn check(&self) -> DmcResult<()> {
        validate_id(self.id)?;
        if !self.db.list_active_for_instance(self.id)?.is_empty()
            || checked_path(self.root, ".dmc/pending_op.json")?.exists()
        {
            return Err(DmcError::instance_busy(
                "Instance has an active run or unfinished operation",
            ));
        }
        Ok(())
    }

    pub(crate) fn commit(&self, kind: &str, changes: Vec<Change>) -> DmcResult<ModMutationResult> {
        self.commit_with_snapshot(kind, changes, None)
    }

    pub(crate) fn commit_with_snapshot(
        &self,
        kind: &str,
        mut changes: Vec<Change>,
        prepared: Option<SnapshotManifest>,
    ) -> DmcResult<ModMutationResult> {
        self.check()?;
        let root = self.root.canonicalize()?;
        let config_path = checked_path(&root, INSTANCE)?;
        let mut text = String::new();
        File::open(config_path)?
            .take(4 * 1024 * 1024 + 1)
            .read_to_string(&mut text)?;
        let invalid = || DmcError::invalid_params("Invalid instance TOML");
        if text.len() > 4 * 1024 * 1024 {
            return Err(invalid());
        }
        let config: InstanceConfig = toml::from_str(&text).map_err(|_| invalid())?;
        config.validate()?;
        if config.id != self.id {
            return Err(invalid());
        }
        let prior = config.mutation_rev;
        let mut seen = BTreeSet::new();
        for change in &mut changes {
            if change.remote.is_none() && change.rel.starts_with("mods/") {
                if let Some(sha) = &change.old {
                    change.remote = self
                        .db
                        .get(&format!("mod_source:{sha}"))?
                        .filter(|url| search::public_mod_url(url))
                        .map(Some);
                }
            }
            if !seen.insert(change.rel.to_lowercase()) || change.rel.eq_ignore_ascii_case(INSTANCE)
            {
                return Err(DmcError::invalid_params("Duplicate transaction target"));
            }
            require_sha(self.root, &change.rel, &change.old)?;
        }
        changes.retain(|c| c.old != c.new.as_ref().map(Replacement::sha));
        if changes.is_empty() {
            return Ok(ModMutationResult {
                mutation_rev: prior,
                pre_snapshot_id: None,
                changed_paths: Vec::new(),
            });
        }
        let next = i64::try_from(prior)
            .ok()
            .and_then(|rev| rev.checked_add(1))
            .ok_or_else(|| DmcError::invalid_params("Instance revision overflow"))?;
        let mut table: toml::Table = toml::from_str(&text).map_err(|_| invalid())?;
        table.insert("mutation_rev".into(), toml::Value::Integer(next));
        let hints = changes
            .iter()
            .filter_map(|c| c.remote.clone().map(|url| (c.rel.clone(), url)))
            .collect::<BTreeMap<_, _>>();
        let snapshot = match prepared {
            Some(snapshot) => {
                for change in &changes {
                    let sha = snapshot
                        .mods
                        .iter()
                        .find(|item| item.rel_path == change.rel)
                        .map(|item| &item.sha256);
                    if sha != change.old.as_ref() {
                        return Err(DmcError::instance_busy(
                            "Mod file changed after batch snapshot",
                        ));
                    }
                }
                snapshot
            }
            None => self
                .snapshots
                .create_snapshot(self.root, prior, kind, &hints)?,
        };
        let config_sha = compute_toml_fingerprint(text.as_bytes());
        if !snapshot
            .configs
            .iter()
            .any(|e| e.rel_path == INSTANCE && e.sha256 == config_sha)
        {
            return Err(DmcError::instance_busy(
                "Instance TOML changed while taking snapshot",
            ));
        }
        let changed_paths = changes.iter().map(|c| c.rel.clone()).collect();
        changes.push(Change {
            rel: INSTANCE.into(),
            old: Some(config_sha),
            new: Some(Replacement::Bytes(
                toml::to_string_pretty(&table)?.into_bytes(),
            )),
            remote: None,
        });
        let stage = Stage::new(self.root)?;
        let mut journal = PendingOpJournal {
            pre_snapshot_id: snapshot.snapshot_id.clone(),
            op_kind: kind.into(),
            created_at: snapshot.created_at,
            items: Vec::with_capacity(changes.len()),
        };
        let mut backups = Vec::new();
        for change in &changes {
            let old_backup_ref = if change.rel == INSTANCE {
                Some("configs.tar.zst::instance.toml".into())
            } else if let Some(sha) = &change.old {
                let backup = stage.0.join("backup");
                copy_synced(&checked_path(self.root, &change.rel)?, &backup)?;
                if sha256_file_sync(&backup)? != *sha {
                    return Err(DmcError::instance_busy(
                        "File changed while preparing recovery",
                    ));
                }
                let record = self.trash.move_to_trash(
                    &backup,
                    self.id,
                    &change.rel,
                    change.remote.is_some(),
                )?;
                let reference = format!("trash/blobs/{}", record.blob_filename);
                backups.push((reference.clone(), sha.clone()));
                Some(reference)
            } else {
                None
            };
            journal.items.push(PendingOpItem {
                rel_path: change.rel.clone(),
                existed_before: change.old.is_some(),
                old_sha256: change.old.clone(),
                expected_new_sha256: change.new.as_ref().map(Replacement::sha),
                old_backup_ref,
            });
        }
        write_pending_op(self.root, &journal)?;
        // 与已在运行的淘汰串行，确认日志标出的备份仍存在后才开始改正式文件。
        for (reference, sha) in &backups {
            let check = self.trash.restore_blob_to(sha, &stage.0.join("check"));
            let intact = check.is_ok()
                && self
                    .db
                    .list_trash_entries()?
                    .iter()
                    .any(|r| format!("trash/blobs/{}", r.blob_filename) == *reference)
                && self.trash.has_valid_blob(sha)?;
            if !intact {
                clear_pending_op(self.root)?;
                return Err(DmcError::rollback_missing_files(
                    "Prepared backup was lost before commit",
                ));
            }
        }
        for change in &changes {
            require_sha(self.root, &change.rel, &change.old)?;
        }
        for (change, item) in changes.iter().zip(&journal.items) {
            if change.new.is_none()
                && changes.iter().any(
                    |c| matches!(&c.new, Some(Replacement::Rename(from, _)) if from == &change.rel),
                )
            {
                continue;
            }
            require_sha(self.root, &change.rel, &change.old)?;
            let dest = checked_path(self.root, &change.rel)?;
            let parent = dest.parent().expect("instance file has a parent");
            match &change.new {
                Some(replacement) => {
                    fs::create_dir_all(parent)?;
                    let temporary = stage.0.join("publish");
                    let from = match replacement {
                        Replacement::Bytes(data) => {
                            let mut file = File::create_new(&temporary)?;
                            file.write_all(data)?;
                            file.sync_all()?;
                            temporary
                        }
                        Replacement::File(file, sha) => {
                            if sha256_file_sync(file)? != *sha {
                                return Err(DmcError::hash_mismatch("Staged file changed"));
                            }
                            file.clone()
                        }
                        Replacement::Rename(rel, sha) => {
                            require_sha(self.root, rel, &Some(sha.clone()))?;
                            checked_path(self.root, rel)?
                        }
                    };
                    fs::rename(&from, &dest)?;
                    sync_dir(from.parent().expect("published file has a parent"))?;
                }
                None => retire(self.root, &dest, item)?,
            }
            for dir in parent.ancestors().take_while(|dir| dir.starts_with(&root)) {
                sync_dir(dir)?;
            }
        }
        clear_pending_op(self.root)?;
        Ok(ModMutationResult {
            mutation_rev: next as u64,
            pre_snapshot_id: Some(snapshot.snapshot_id),
            changed_paths,
        })
    }
}

pub(crate) struct Stage(pub(crate) PathBuf);

impl Stage {
    pub(crate) fn new(root: &Path) -> DmcResult<Self> {
        let meta = checked_path(root, ".dmc")?;
        fs::create_dir_all(&meta)?;
        let dir = meta.join(format!(".m2-stage-{}", Ulid::new()));
        fs::create_dir(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(crate) fn copy_synced(source: &Path, dest: &Path) -> DmcResult<()> {
    let mut to = File::create_new(dest)?;
    io::copy(&mut File::open(source)?, &mut to)?;
    to.sync_all()?;
    Ok(())
}

fn sync_dir(_path: &Path) -> DmcResult<()> {
    #[cfg(unix)]
    File::open(_path)?.sync_all()?;
    Ok(())
}

fn require_sha(root: &Path, rel: &str, sha: &Option<String>) -> DmcResult<()> {
    if existing_sha(root, rel)? != *sha {
        return Err(DmcError::instance_busy(
            "Instance file changed or target already exists",
        ));
    }
    Ok(())
}

pub(crate) fn is_link(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    if std::os::windows::fs::MetadataExt::file_attributes(meta) & 0x400 != 0 {
        return true;
    }
    meta.is_symlink()
}

pub(crate) fn checked_path(root: &Path, rel: &str) -> DmcResult<PathBuf> {
    let mode = if matches!(rel, INSTANCE | ".dmc" | ".dmc/pending_op.json")
        || rel.starts_with(".dmc/game_logs/")
    {
        SandboxAccessMode::CoreInternal
    } else {
        SandboxAccessMode::PlayerContent
    };
    let root = root.canonicalize()?;
    let path = resolve_in_sandbox(&root, rel, mode)?;
    let mut cursor = root;
    for part in rel.split('/') {
        cursor.push(part);
        if fs::symlink_metadata(&cursor).is_ok_and(|m| is_link(&m)) {
            return Err(DmcError::sandbox_violation(
                "Links cannot be mutation or log targets",
            ));
        }
    }
    if path != cursor {
        return Err(DmcError::sandbox_violation("Noncanonical instance path"));
    }
    Ok(path)
}

pub(crate) fn existing_sha(root: &Path, rel: &str) -> DmcResult<Option<String>> {
    let path = checked_path(root, rel)?;
    match fs::symlink_metadata(&path) {
        Ok(meta) if meta.is_file() && !is_link(&meta) => sha256_file_sync(&path).map(Some),
        Ok(_) => Err(DmcError::sandbox_violation(
            "Expected a regular instance file",
        )),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err.into()),
    }
}

fn retire(root: &Path, path: &Path, item: &PendingOpItem) -> DmcResult<()> {
    // 日志指向的副本已刷盘。把原文件同卷改名至该条目，落盘间断仍能恢复。
    let data = root.canonicalize()?;
    let blob = data.parent().and_then(Path::parent).and_then(|data| {
        let rel = item.old_backup_ref.as_deref()?;
        let candidate = resolve_in_sandbox(data, rel, SandboxAccessMode::CoreInternal).ok()?;
        (candidate == data.join(rel) && candidate.is_file()).then_some(candidate)
    });
    if let Some(blob) = blob {
        fs::rename(path, &blob)?;
        sync_dir(blob.parent().expect("trash blob has a parent"))?;
    } else {
        fs::remove_file(path)?;
    }
    Ok(())
}
