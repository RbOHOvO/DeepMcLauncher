//! 白名单三方差异、试跑覆盖评估与正式实例的可恢复应用事务。

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

#[path = "apply_files.rs"]
mod files;
use std::sync::Arc;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use self::files::{check_post_merge_budget, prepare_files, require_sha};
use crate::storage::{
    clone_io, compute_toml_fingerprint, AppDb, InstanceLockManager, PendingOpItem,
    PendingOpJournal, SnapshotManager, TrashStore,
};
use crate::{DmcError, DmcResult, ErrorCode};

use super::{
    blocking, checked_root, copy, destroy, load_state, require_idle, validate_clone_id,
    CloneDiffEntry, CloneDiffKind, CloneDiffReport, CloneVerificationStatus, INSTANCE,
};

use super::diff::{build_diff, evaluate_partial_selection};

/// 应用整份副本或指定勾选范围。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CloneApplyRequest {
    /// 副本标识。
    pub clone_id: String,
    /// 描述勾选项，缺省时应用整份差异。
    #[serde(default)]
    pub selected_paths: Option<Vec<String>>,
    /// 已确认覆盖正式实例的冲突文件。
    #[serde(default)]
    pub force_overwrite_conflicts: bool,
    /// 审批时逐项确认的差异内容，缺省时兼容原有调用方。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_entries: Option<BTreeMap<String, ExpectedCloneApplyEntry>>,
    /// 审批时全量差异的试跑验证状态。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_trial_verified: Option<bool>,
    /// 审批时确认的正式实例标识。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_source_instance_id: Option<String>,
    /// 审批时展示的完整差异路径，包括未勾选的文件。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_all_diff_paths: Option<BTreeSet<String>>,
}

/// 一项已审批差异的类型与两侧文件指纹。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ExpectedCloneApplyEntry {
    /// 副本文件的 SHA-256，缺失时为空。
    pub clone_sha256: Option<String>,
    /// 正式文件的 SHA-256，缺失时为空。
    pub formal_sha256: Option<String>,
    /// 相对副本基线的变更种类。
    pub change_kind: CloneDiffKind,
}

impl From<&CloneDiffEntry> for ExpectedCloneApplyEntry {
    fn from(entry: &CloneDiffEntry) -> Self {
        Self {
            clone_sha256: entry.clone_sha256.clone(),
            formal_sha256: entry.current_formal_sha256.clone(),
            change_kind: entry.kind,
        }
    }
}

/// 正式实例应用成功后的撤回锚点和变更结果。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CloneApplyOutcome {
    /// 前置轻快照标识。
    pub snapshot_id: String,
    /// 应用前的修订号。
    pub before_rev: u64,
    /// 应用后的修订号。
    pub after_rev: u64,
    /// 实际变更的玩家文件路径。
    pub applied_paths: Vec<String>,
    /// 应用后的文件指纹，被删除的路径记录为空值。
    pub target_fingerprints: BTreeMap<String, Option<String>>,
    /// 本次所选变更的试跑验证状态。
    pub verification_status: CloneVerificationStatus,
    /// 对应状态的中文警示。
    pub warning_zh: Option<String>,
}

/// 在副本和正式实例写锁内提交，并在成功后销毁副本。
pub async fn apply_clone(
    data_root: &Path,
    req: CloneApplyRequest,
    snapshots: SnapshotManager,
    trash: TrashStore,
    db: Arc<AppDb>,
) -> DmcResult<CloneApplyOutcome> {
    validate_clone_id(&req.clone_id)?;
    let clone_guard = InstanceLockManager
        .acquire_for_clone(&req.clone_id, &db)
        .await?;
    let (root, state) = load_state(data_root, &req.clone_id)?;
    super::bisect::require_inactive(&root)?;
    let id = state.meta.source_instance_id;
    let instance_guard = InstanceLockManager.acquire_for_write(&id, &db).await?;
    let data_root = data_root.to_owned();
    blocking(move || {
        let (_clone_guard, _instance_guard) = (clone_guard, instance_guard);
        let (clone, state) = load_state(&data_root, &req.clone_id)?;
        if state.meta.source_instance_id != id
            || req
                .expected_source_instance_id
                .as_deref()
                .is_some_and(|expected| expected != id)
        {
            return Err(DmcError::conflict("副本来源已变更。"));
        }
        let formal = checked_root(&data_root, "instances", &id)?;
        require_idle(&formal)?;
        let bound = crate::content::bind_mutation_root(&formal)?;
        let config = bound
            .target(Path::new(INSTANCE), false)?
            .read_bounded(4 * 1024 * 1024)?;
        let diff = build_diff(&clone, &state, &formal, &config)?;
        let selection = evaluate_partial_selection(&diff, req.selected_paths.as_deref());
        let selected: BTreeSet<_> = selection.selected_paths.iter().collect();
        check_approval(&req, &diff, &selected)?;
        if req
            .selected_paths
            .as_ref()
            .is_some_and(|paths| paths.iter().any(|p| !selected.contains(p)))
        {
            return Err(DmcError::invalid_params("所选文件不在当前副本差异中。"));
        }
        let changes: Vec<_> = diff
            .entries
            .iter()
            .filter(|e| selected.contains(&e.rel_path) && e.current_formal_sha256 != e.clone_sha256)
            .collect();
        if changes.is_empty() {
            return Err(DmcError::invalid_params(
                "没有待应用的有效文件变更；若需放弃副本请调用 instance.discard_clone。",
            ));
        }
        if !req.force_overwrite_conflicts && changes.iter().any(|e| e.conflicts_with_formal) {
            return Err(DmcError::new(
                ErrorCode::CloneBaseConflict,
                "所选变更中存在与正式实例冲突的文件。",
            ));
        }
        let before_rev = diff.current_formal_rev;
        let after_rev = before_rev
            .checked_add(1)
            .filter(|rev| i64::try_from(*rev).is_ok())
            .ok_or_else(|| DmcError::invalid_params("正式实例修订号已达上限。"))?;
        let mut table: toml::Table = toml::from_str(
            std::str::from_utf8(&config)
                .map_err(|_| DmcError::invalid_params("版本配置必须为 UTF-8。"))?,
        )?;
        table.insert(
            "mutation_rev".into(),
            toml::Value::Integer(after_rev as i64),
        );
        let next_config = toml::to_string_pretty(&table)?.into_bytes();
        check_post_merge_budget(&formal, &changes, next_config.len() as u64, |rel| {
            crate::storage::snapshot_budget::config_size(&clone, rel)
        })?;
        let snapshot =
            snapshots.create_snapshot(&formal, before_rev, "apply_clone", &BTreeMap::new())?;
        let config_sha = compute_toml_fingerprint(&config);
        if !snapshot
            .configs
            .iter()
            .any(|e| e.rel_path == INSTANCE && e.sha256 == config_sha)
        {
            return Err(DmcError::instance_busy("拍摄前置快照时版本配置已变更。"));
        }
        clone_io::with_trash(&trash, || {
            let mut items = Vec::with_capacity(changes.len() + 1);
            for entry in &changes {
                let rel = &entry.rel_path;
                if !copy::is_player_path(rel) {
                    return Err(DmcError::sandbox_violation("副本差异超出玩家文件范围。"));
                }
                let old = entry.current_formal_sha256.clone();
                require_sha(&formal, rel, &old)?;
                require_sha(&clone, rel, &entry.clone_sha256)?;
                let old_backup_ref = match &old {
                    Some(sha)
                        if snapshot
                            .configs
                            .iter()
                            .any(|c| c.rel_path == *rel && c.sha256 == *sha) =>
                    {
                        Some(format!("configs.tar.zst::{rel}"))
                    }
                    Some(sha) => {
                        let remote = rel.starts_with("mods/")
                            && db.get(&format!("mod_source:{sha}"))?.is_some();
                        let (src, dst) = (&diff.source_instance_id, sha.clone());
                        Some(clone_io::backup(&trash, &formal, src, rel, dst, remote)?)
                    }
                    None => None,
                };
                items.push(PendingOpItem {
                    rel_path: rel.clone(),
                    existed_before: old.is_some(),
                    old_sha256: old,
                    expected_new_sha256: entry.clone_sha256.clone(),
                    old_backup_ref,
                });
            }
            items.push(PendingOpItem {
                rel_path: INSTANCE.into(),
                existed_before: true,
                old_sha256: Some(config_sha),
                expected_new_sha256: Some(compute_toml_fingerprint(&next_config)),
                old_backup_ref: Some("configs.tar.zst::instance.toml".into()),
            });
            let journal = PendingOpJournal {
                pre_snapshot_id: snapshot.snapshot_id.clone(),
                op_kind: snapshot.op_kind,
                created_at: snapshot.created_at,
                items,
            };
            let mut staged = prepare_files(&bound, &clone, &journal, &next_config)?;
            check_post_merge_budget(&formal, &changes, next_config.len() as u64, |rel| {
                staged[rel].size()
            })?;
            if req.expected_all_diff_paths.is_some() {
                let refreshed = build_diff(&clone, &state, &formal, &config)?;
                check_full_diff_scope(&req, &refreshed)?;
            }
            let pending = bound.target(Path::new(".dmc/pending_op.json"), false)?;
            for item in &journal.items {
                require_sha(&formal, &item.rel_path, &item.old_sha256)?;
            }
            bound.verify()?;
            pending.write_pending(&journal)?;
            for item in &journal.items {
                staged
                    .get_mut(&item.rel_path)
                    .expect("prepared journal target")
                    .commit(&item.old_sha256)?;
            }
            pending.unlink()
        })?;
        destroy(&clone)
            .map_err(|err| err.with_hint("正式实例已提交并保留前置快照，副本清理失败。"))?;
        Ok(CloneApplyOutcome {
            snapshot_id: snapshot.snapshot_id,
            before_rev,
            after_rev,
            applied_paths: changes.iter().map(|entry| entry.rel_path.clone()).collect(),
            target_fingerprints: changes
                .iter()
                .map(|entry| (entry.rel_path.clone(), entry.clone_sha256.clone()))
                .collect(),
            verification_status: selection.verification_status,
            warning_zh: selection.warning_zh,
        })
    })
    .await
}

fn check_approval(
    req: &CloneApplyRequest,
    diff: &CloneDiffReport,
    selected: &BTreeSet<&String>,
) -> DmcResult<()> {
    check_full_diff_scope(req, diff)?;
    if req
        .expected_trial_verified
        .is_some_and(|expected| expected != diff.trial_verified)
    {
        return Err(DmcError::conflict("副本试跑验证状态在审批后已变更。"));
    }
    if let Some(expected) = &req.expected_entries {
        let approved = req.selected_paths.as_ref().map_or(expected.len(), Vec::len);
        let actual = diff
            .entries
            .iter()
            .filter(|entry| selected.contains(&entry.rel_path));
        if selected.len() != approved
            || actual.into_iter().any(|entry| {
                expected.get(&entry.rel_path) != Some(&ExpectedCloneApplyEntry::from(entry))
            })
        {
            return Err(DmcError::conflict(
                "所选差异的文件内容或类型在审批后已变更。",
            ));
        }
    }
    Ok(())
}

fn check_full_diff_scope(req: &CloneApplyRequest, diff: &CloneDiffReport) -> DmcResult<()> {
    if let Some(approved) = &req.expected_all_diff_paths {
        let actual: BTreeSet<_> = diff
            .entries
            .iter()
            .map(|entry| entry.rel_path.clone())
            .collect();
        if *approved != actual {
            return Err(DmcError::conflict("副本差异路径在审批后已变更。"));
        }
    }
    Ok(())
}
