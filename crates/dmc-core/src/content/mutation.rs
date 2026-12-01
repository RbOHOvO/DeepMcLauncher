//! Verify planned instance changes and take their recovery snapshot before publication.

mod publish;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use super::{checked_path, mods::ModMutationResult, search, INSTANCE};
use crate::error::{DmcError, DmcResult, ErrorCode};
use crate::storage::dir_handle::{BoundDir, BoundTarget};
use crate::storage::{
    compute_toml_fingerprint, validate_id, AppDb, SnapshotManager, SnapshotManifest, TrashStore,
};
use crate::types::InstanceConfig;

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
        self.commit_with_expected_fingerprint(None, kind, changes, hints)
    }

    /// 携带规划期 `instance.toml` 指纹与远端溯源提交文件事务，外部并发改写时立即冲突中止。
    pub(crate) fn commit_with_expected_fingerprint(
        &self,
        expected_instance_fingerprint: Option<&str>,
        kind: &str,
        changes: Vec<Change>,
        hints: BTreeMap<String, Option<String>>,
    ) -> DmcResult<ModMutationResult> {
        let bound = bind_mutation_root(self.root)?;
        self.commit_bound(&bound, expected_instance_fingerprint, kind, changes, hints)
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
        let (text, prior) = current_revision(&bytes, self.id)?;
        let mut original_targets = self.check_targets(bound, &mut changes)?;
        changes.retain(|c| c.old != c.new.as_ref().map(Replacement::sha));
        if changes.is_empty() {
            return Ok(mutation_result(&changes, prior));
        }
        let next = i64::try_from(prior)
            .ok()
            .and_then(|rev| rev.checked_add(1))
            .ok_or_else(|| DmcError::invalid_params("Instance revision overflow"))?;
        let mut table: toml::Table =
            toml::from_str(text).map_err(|_| DmcError::invalid_params("Invalid instance TOML"))?;
        table.insert("mutation_rev".into(), toml::Value::Integer(next));
        hints.extend(
            changes
                .iter()
                .filter_map(|c| c.remote.clone().map(|url| (c.rel.clone(), url))),
        );
        let snapshot = self
            .snapshots
            .create_snapshot_bound(bound, prior, kind, &hints)?;
        if !snapshot_contains(&snapshot, INSTANCE, &config_sha) {
            return Err(DmcError::instance_busy(
                "Instance TOML changed while taking snapshot",
            ));
        }
        let mut result = mutation_result(&changes, next as u64);
        changes.push(Change {
            rel: INSTANCE.into(),
            old: Some(config_sha),
            new: Some(Replacement::Bytes(
                toml::to_string_pretty(&table)?.into_bytes(),
            )),
            remote: None,
        });
        original_targets.insert(INSTANCE.to_owned(), Some(config_file));
        self.publish(bound, kind, &snapshot, &changes, original_targets)?;
        result.pre_snapshot_id = Some(snapshot.snapshot_id);
        Ok(result)
    }

    fn check_targets(
        &self,
        bound: &BoundDir,
        changes: &mut [Change],
    ) -> DmcResult<BTreeMap<String, Option<BoundTarget>>> {
        let mut seen = BTreeSet::new();
        let mut original_targets = BTreeMap::new();
        for change in changes {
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
        Ok(original_targets)
    }
}

fn current_revision<'a>(bytes: &'a [u8], id: &str) -> DmcResult<(&'a str, u64)> {
    let invalid = || DmcError::invalid_params("Invalid instance TOML");
    let text = std::str::from_utf8(bytes).map_err(|_| invalid())?;
    let config: InstanceConfig = toml::from_str(text).map_err(|_| invalid())?;
    config.validate()?;
    if config.id != id {
        return Err(invalid());
    }
    Ok((text, config.mutation_rev))
}

fn mutation_result(changes: &[Change], mutation_rev: u64) -> ModMutationResult {
    let changed_paths = changes.iter().map(|c| c.rel.clone()).collect();
    let before_fingerprints = changes
        .iter()
        .map(|c| (c.rel.clone(), c.old.clone()))
        .collect();
    let after_fingerprints = changes
        .iter()
        .map(|c| (c.rel.clone(), c.new.as_ref().map(Replacement::sha)))
        .collect();
    ModMutationResult {
        mutation_rev,
        warnings: Vec::new(),
        pre_snapshot_id: None,
        changed_paths,
        before_fingerprints,
        after_fingerprints,
    }
}

fn snapshot_contains(snapshot: &SnapshotManifest, path: &str, sha: &str) -> bool {
    // Snapshot creation sorts config entries by relative path.
    snapshot
        .configs
        .binary_search_by(|entry| entry.rel_path.as_str().cmp(path))
        .is_ok_and(|i| snapshot.configs[i].sha256 == sha)
}

/// 绑定锁内传入的根目录，保留兼容的系统目录别名。
pub(crate) fn bind_mutation_root(root: &Path) -> DmcResult<BoundDir> {
    BoundDir::open_trusted_root(root)
}

fn require_sha(current: Option<String>, expected: &Option<String>) -> DmcResult<()> {
    if current != *expected {
        return Err(DmcError::instance_busy(
            "Instance file changed or target already exists",
        ));
    }
    Ok(())
}
