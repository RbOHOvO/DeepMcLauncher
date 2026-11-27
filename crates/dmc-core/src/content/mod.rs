//! 模组体检、中文搜索、0 AI 模组维护与离线崩溃诊断模块总入口（M2 里程碑）。
//!
//! 严格遵守 INV-01 零 AI 依赖红线：提供 3 层防解压炸弹 Jar-in-Jar 关系图体检（`inspector`）、
//! 15 条 PCL2 级离线崩溃诊断与全文件脱敏黄金四件套 ZIP 导出（`crash`），以及
//! SQLite `trigram` 0ms 中文搜 Mod、Modrinth 聚合与 0 AI 补前置/批量更新。

/// 离线崩溃诊断与脱敏导出。
pub mod crash;
/// 模组关系图与套娃体检。
pub mod inspector;
mod mod_meta;
/// 模组文件维护和确定性安装。
pub mod mods;
mod mods_resolver;
/// 中文词典与 Modrinth 聚合市场。
pub mod search;

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::error::{DmcError, DmcResult, ErrorCode};
use crate::storage::dir_handle::{BoundDir, BoundTarget};
use crate::storage::{
    compute_toml_fingerprint, sha256_file_sync, validate_id, AppDb, PendingOpItem,
    PendingOpJournal, SnapshotManager, SnapshotModEntry, TrashStore,
};
use crate::types::InstanceConfig;

use self::mods::ModMutationResult;
use crate::security::resolve_in_sandbox;
use crate::types::SandboxAccessMode;

const INSTANCE: &str = "instance.toml";

/// 正式实例文件事务所需的锁域和存储依赖。
pub(crate) struct Mutation<'a> {
    /// 正式实例根目录。
    pub(crate) root: &'a Path,
    /// 正式实例标识。
    pub(crate) id: &'a str,
    /// 生成事务前快照的仓库。
    pub(crate) snapshots: &'a SnapshotManager,
    /// 保存旧内容的回收区。
    pub(crate) trash: &'a TrashStore,
    /// 运行状态与溯源数据库。
    pub(crate) db: &'a AppDb,
}

/// 一个待提交文件的旧指纹和变更内容。
pub(crate) struct Change {
    /// 实例内的相对目标。
    pub(crate) rel: String,
    /// 旧文件 SHA-256，缺失时为空。
    pub(crate) old: Option<String>,
    /// 新文件来源，删除时为空。
    pub(crate) new: Option<Replacement>,
    /// 外层有值表示旧文件有远端来源，内层记录经验证的地址。
    pub(crate) remote: Option<Option<String>>,
}

/// 事务发布新文件的来源。
pub(crate) enum Replacement {
    /// 已准备好的内存内容。
    Bytes(Vec<u8>),
    /// 暂存文件和期望的 SHA-256。
    File(PathBuf, String),
    /// 同实例内的源相对路径和期望的 SHA-256。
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
    /// 校验实例 ID 并拒绝未完成事务或活跃进程。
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

    /// 在调用方持有实例锁时提交文件事务。
    pub(crate) fn commit(&self, kind: &str, changes: Vec<Change>) -> DmcResult<ModMutationResult> {
        self.commit_with_hints(kind, changes, BTreeMap::new())
    }

    /// 携带已知远端溯源提交文件事务。
    pub(crate) fn commit_with_hints(
        &self,
        kind: &str,
        changes: Vec<Change>,
        hints: BTreeMap<String, Option<String>>,
    ) -> DmcResult<ModMutationResult> {
        let bound = bind_mutation_root(self.root)?;
        self.commit_bound(&bound, None, kind, changes, hints)
    }

    /// 复核已绑定实例目录的身份与预期配置指纹，然后提交事务。
    pub(crate) fn commit_bound(
        &self,
        bound: &BoundDir,
        expected_instance_fingerprint: Option<&str>,
        kind: &str,
        mut changes: Vec<Change>,
        mut hints: BTreeMap<String, Option<String>>,
    ) -> DmcResult<ModMutationResult> {
        bound.verify()?;
        self.check()?;
        let config_file = bound.target(Path::new(INSTANCE), false)?;
        let bytes = config_file.read_bounded(4 * 1024 * 1024)?;
        let config_sha = compute_toml_fingerprint(&bytes);
        if expected_instance_fingerprint.is_some_and(|expected| expected != config_sha) {
            return Err(DmcError::conflict("Instance TOML changed after binding"));
        }
        let invalid = || DmcError::invalid_params("Invalid instance TOML");
        let text = std::str::from_utf8(&bytes).map_err(|_| invalid())?;
        let config: InstanceConfig = toml::from_str(text).map_err(|_| invalid())?;
        config.validate()?;
        if config.id != self.id {
            return Err(invalid());
        }
        let prior = config.mutation_rev;
        let mut seen = BTreeSet::new();
        let mut original_targets = BTreeMap::new();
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
            checked_path(self.root, &change.rel)?;
            let target = match bound.target(Path::new(&change.rel), false) {
                Err(err) if err.code == ErrorCode::NotFound => None,
                result => Some(result?),
            };
            require_sha(
                target.as_ref().map(BoundTarget::sha).transpose()?.flatten(),
                &change.old,
            )?;
            original_targets.insert(change.rel.clone(), target);
        }
        changes.retain(|c| c.old != c.new.as_ref().map(Replacement::sha));
        if changes.is_empty() {
            return Ok(ModMutationResult {
                mutation_rev: prior,
                pre_snapshot_id: None,
                changed_paths: Vec::new(),
                before_fingerprints: BTreeMap::new(),
            });
        }
        let next = i64::try_from(prior)
            .ok()
            .and_then(|rev| rev.checked_add(1))
            .ok_or_else(|| DmcError::invalid_params("Instance revision overflow"))?;
        let mut table: toml::Table = toml::from_str(text).map_err(|_| invalid())?;
        table.insert("mutation_rev".into(), toml::Value::Integer(next));
        hints.extend(
            changes
                .iter()
                .filter_map(|c| c.remote.clone().map(|url| (c.rel.clone(), url))),
        );
        let snapshot = self
            .snapshots
            .create_snapshot_bound(bound, prior, kind, &hints)?;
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
        let before_fingerprints = changes
            .iter()
            .map(|c| (c.rel.clone(), c.old.clone()))
            .collect();
        changes.push(Change {
            rel: INSTANCE.into(),
            old: Some(config_sha),
            new: Some(Replacement::Bytes(
                toml::to_string_pretty(&table)?.into_bytes(),
            )),
            remote: None,
        });
        original_targets.insert(INSTANCE.to_owned(), Some(config_file));
        let _trash_guard = self.trash.lock()?;
        let mut journal = PendingOpJournal {
            pre_snapshot_id: snapshot.snapshot_id.clone(),
            op_kind: kind.into(),
            created_at: snapshot.created_at,
            items: Vec::with_capacity(changes.len()),
        };
        let mut targets = BTreeMap::new();
        for change in &changes {
            let target = match original_targets.remove(&change.rel).flatten() {
                Some(target) => target,
                None => bound.target(Path::new(&change.rel), change.new.is_some())?,
            };
            require_sha(target.sha()?, &change.old)?;
            let old_backup_ref = match &change.old {
                Some(sha)
                    if snapshot
                        .configs
                        .iter()
                        .any(|entry| entry.rel_path == change.rel && entry.sha256 == *sha) =>
                {
                    Some(format!("configs.tar.zst::{}", change.rel))
                }
                Some(sha) => Some(self.backup(change, &target, sha)?),
                None => None,
            };
            journal.items.push(PendingOpItem {
                rel_path: change.rel.clone(),
                existed_before: change.old.is_some(),
                old_sha256: change.old.clone(),
                expected_new_sha256: change.new.as_ref().map(Replacement::sha),
                old_backup_ref,
            });
            targets.insert(change.rel.as_str(), target);
        }
        let pending = bound.target(Path::new(".dmc/pending_op.json"), false)?;
        bound.verify()?;
        require_sha(
            targets[INSTANCE].sha()?,
            &journal.items.last().expect("instance TOML").old_sha256,
        )?;
        pending.write_pending(&journal)?;
        for (change, item) in changes.iter().zip(&journal.items) {
            let dest = &targets[change.rel.as_str()];
            require_sha(dest.sha()?, &change.old)?;
            match &change.new {
                Some(Replacement::Bytes(data)) => {
                    dest.replace(|file| Ok(file.write_all(data)?))?;
                }
                Some(Replacement::File(file, sha)) => {
                    dest.copy_verified(File::open(file)?, sha)?;
                }
                Some(Replacement::Rename(rel, sha)) => {
                    let source = targets
                        .get(rel.as_str())
                        .ok_or_else(|| DmcError::invalid_params("Untracked rename source"))?;
                    require_sha(source.sha()?, &Some(sha.clone()))?;
                    source.rename_to(dest)?;
                }
                None if changes.iter().any(
                    |c| matches!(&c.new, Some(Replacement::Rename(from, _)) if from == &change.rel),
                ) => {}
                None => {
                    if let Some(blob) = item
                        .old_backup_ref
                        .as_deref()
                        .map(|reference| self.trash.retirement_target(reference))
                        .transpose()?
                        .flatten()
                    {
                        dest.rename_to(&blob)?;
                    } else {
                        dest.unlink()?;
                    }
                }
            }
        }
        pending.unlink()?;
        Ok(ModMutationResult {
            mutation_rev: next as u64,
            pre_snapshot_id: Some(snapshot.snapshot_id),
            changed_paths,
            before_fingerprints,
        })
    }
    fn backup(&self, change: &Change, target: &BoundTarget, sha: &str) -> DmcResult<String> {
        let (mut source, size_bytes) = target
            .open()?
            .ok_or_else(|| DmcError::instance_busy("File changed while preparing recovery"))?;
        self.trash.backup(
            self.id,
            &SnapshotModEntry {
                rel_path: change.rel.clone(),
                sha256: sha.to_owned(),
                size_bytes,
                has_remote_source: change.remote.is_some(),
                remote_url: None,
            },
            &mut source,
        )
    }
}

/// 绑定锁内传入的根目录，保留兼容的系统目录别名。
pub(crate) fn bind_mutation_root(root: &Path) -> DmcResult<BoundDir> {
    if is_link(&fs::symlink_metadata(root)?) {
        return Err(DmcError::sandbox_violation("Instance root is a link"));
    }
    let absolute = std::path::absolute(root)?;
    let (parent, name) = absolute
        .parent()
        .zip(absolute.file_name())
        .ok_or_else(|| DmcError::sandbox_violation("Missing instance root"))?;
    BoundDir::open(&parent.canonicalize()?.join(name))
}

fn require_sha(current: Option<String>, expected: &Option<String>) -> DmcResult<()> {
    if current != *expected {
        return Err(DmcError::instance_busy(
            "Instance file changed or target already exists",
        ));
    }
    Ok(())
}

/// 判断软链和 Windows 重解析点。
pub(crate) fn is_link(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    if std::os::windows::fs::MetadataExt::file_attributes(meta) & 0x400 != 0 {
        return true;
    }
    meta.is_symlink()
}

/// 校验实例路径及全部现有组件，拒绝路径别名。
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

/// 读取普通实例文件指纹，文件缺失时返回空值。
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
