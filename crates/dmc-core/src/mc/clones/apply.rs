//! 白名单三方差异、试跑覆盖评估与正式实例的可恢复应用事务。

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::storage::{
    clear_pending_op, clone_io, compute_toml_fingerprint, write_pending_op, AppDb,
    InstanceLockManager, PendingOpItem, PendingOpJournal, SnapshotManager, TrashStore,
};
use crate::{DmcError, DmcResult, ErrorCode, InstanceConfig};

use super::{
    blocking, checked_root, copy, destroy, full_status, load_state, require_idle,
    validate_clone_id, CloneState, INSTANCE,
};

/// 副本相对创建基线的文件变化。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CloneDiffKind {
    /// 新增文件。
    Added,
    /// 替换原有文件。
    Modified,
    /// 移除原有文件。
    Deleted,
}

/// 一项可选的玩家文件变更及三个版本的指纹。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CloneDiffEntry {
    /// 文件在实例中的相对路径。
    pub rel_path: String,
    /// 相对副本基线的变更种类。
    pub kind: CloneDiffKind,
    /// 创建副本时的正式文件指纹。
    pub base_sha256: Option<String>,
    /// 副本当前文件指纹。
    pub clone_sha256: Option<String>,
    /// 正式实例当前文件指纹。
    pub current_formal_sha256: Option<String>,
    /// 正式与副本分别改成了不同内容。
    pub conflicts_with_formal: bool,
}

/// 所选变更适用的试跑验证状态。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CloneVerificationStatus {
    /// 全量变更与已验证副本一致。
    VerifiedFull,
    /// 当前只选择了一部分变更。
    UnverifiedPartialSelection,
    /// 当前副本文件没有匹配的试跑验证。
    NotTrialVerified,
}

/// 用于展示与应用的副本变化报告。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CloneDiffReport {
    /// 副本标识。
    pub clone_id: String,
    /// 源正式实例标识。
    pub source_instance_id: String,
    /// 创建副本时的修订号。
    pub base_mutation_rev: u64,
    /// 正式实例当前修订号。
    pub current_formal_rev: u64,
    /// 任意变更是否存在三方冲突。
    pub has_conflicts: bool,
    /// 当前完整副本是否经过试跑验证。
    pub trial_verified: bool,
    /// 全量变更的试跑验证状态。
    pub verification_status: CloneVerificationStatus,
    /// 对应状态的中文警示。
    pub warning_zh: Option<String>,
    /// 按相对路径排序的玩家文件变更。
    pub entries: Vec<CloneDiffEntry>,
}

/// 勾选项对应的应用范围和验证结果。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SelectionEvaluation {
    /// 实际勾选的差异路径。
    pub selected_paths: Vec<String>,
    /// 勾选状态的试跑验证等级。
    pub verification_status: CloneVerificationStatus,
    /// 界面可作为黄色警示展示的文案。
    pub warning_zh: Option<String>,
}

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

/// 对比已存在副本与基线及当前正式实例的白名单文件。
pub fn diff_clone(data_root: &Path, clone_id: &str) -> DmcResult<CloneDiffReport> {
    let (root, state) = load_state(data_root, clone_id)?;
    let formal = checked_root(data_root, "instances", &state.meta.source_instance_id)?;
    let config = clone_io::read_config(&formal)?;
    build_diff(&root, &state, &formal, &config)
}

/// 计算勾选范围。只要少选一项就降低验证等级。
pub fn evaluate_partial_selection(
    diff: &CloneDiffReport,
    selected_paths: Option<&[String]>,
) -> SelectionEvaluation {
    let selected = selected_paths.map(|paths| paths.iter().collect::<BTreeSet<_>>());
    let paths: Vec<_> = diff
        .entries
        .iter()
        .filter(|entry| {
            selected
                .as_ref()
                .is_none_or(|set| set.contains(&entry.rel_path))
        })
        .map(|entry| entry.rel_path.clone())
        .collect();
    let (verification_status, warning_zh) = if paths.len() != diff.entries.len() {
        (
            CloneVerificationStatus::UnverifiedPartialSelection,
            Some("当前部分选择未经试启动验证".into()),
        )
    } else {
        full_status(diff.trial_verified)
    };
    SelectionEvaluation {
        selected_paths: paths,
        verification_status,
        warning_zh,
    }
}

fn build_diff(
    clone: &Path,
    state: &CloneState,
    formal: &Path,
    config: &[u8],
) -> DmcResult<CloneDiffReport> {
    let meta = &state.meta;
    let current = copy::fingerprints(clone, true)?;
    let formal_hashes = copy::fingerprints(formal, false)?;
    let trial_verified =
        meta.trial_verified && state.verified_fingerprints.as_ref() == Some(&current);
    let (verification_status, warning_zh) = full_status(trial_verified);
    let base = &meta.baseline_fingerprints;
    let paths: BTreeSet<_> = base
        .keys()
        .chain(current.keys())
        .filter(|p| *p != INSTANCE)
        .collect();
    let entries: Vec<_> = paths
        .into_iter()
        .filter_map(|rel| {
            let old = base.get(rel);
            let new = current.get(rel);
            if old == new {
                return None;
            }
            let formal = formal_hashes.get(rel);
            Some(CloneDiffEntry {
                rel_path: rel.clone(),
                kind: match (old, new) {
                    (None, _) => CloneDiffKind::Added,
                    (_, None) => CloneDiffKind::Deleted,
                    _ => CloneDiffKind::Modified,
                },
                base_sha256: old.cloned(),
                clone_sha256: new.cloned(),
                current_formal_sha256: formal.cloned(),
                conflicts_with_formal: formal != old && formal != new,
            })
        })
        .collect();
    let text = std::str::from_utf8(config)
        .map_err(|_| DmcError::invalid_params("版本配置必须为 UTF-8。"))?;
    let config: InstanceConfig = toml::from_str(text)?;
    config.validate()?;
    if config.id != meta.source_instance_id {
        return Err(DmcError::sandbox_violation(
            "正式实例配置与副本来源不匹配。",
        ));
    }
    Ok(CloneDiffReport {
        clone_id: meta.clone_id.clone(),
        source_instance_id: meta.source_instance_id.clone(),
        base_mutation_rev: meta.base_mutation_rev,
        current_formal_rev: config.mutation_rev,
        has_conflicts: entries.iter().any(|entry| entry.conflicts_with_formal),
        trial_verified,
        verification_status,
        warning_zh,
        entries,
    })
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
    let (clone, state) = load_state(data_root, &req.clone_id)?;
    let id = &state.meta.source_instance_id;
    let instance_guard = InstanceLockManager.acquire_for_write(id, &db).await?;
    let formal = checked_root(data_root, "instances", id)?;
    blocking(move || {
        let (_clone_guard, _instance_guard) = (clone_guard, instance_guard);
        require_idle(&formal)?;
        let config = clone_io::read_config(&formal)?;
        let diff = build_diff(&clone, &state, &formal, &config)?;
        let selection = evaluate_partial_selection(&diff, req.selected_paths.as_deref());
        let selected: BTreeSet<_> = selection.selected_paths.iter().collect();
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
        copy::check_config_budget(
            &clone,
            changes
                .iter()
                .filter(|e| e.clone_sha256.is_some())
                .map(|e| e.rel_path.as_str()),
        )?;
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
            for item in &journal.items {
                require_sha(&formal, &item.rel_path, &item.old_sha256)?;
            }
            write_pending_op(&formal, &journal)?;
            for item in &journal.items {
                let rel = &item.rel_path;
                require_sha(&formal, rel, &item.old_sha256)?;
                match item.expected_new_sha256.as_deref() {
                    Some(_) if rel == INSTANCE => {
                        clone_io::replace_meta(&formal, INSTANCE, &next_config)?
                    }
                    Some(sha) => {
                        let (mut source, _) = clone_io::open(&clone, rel)?
                            .ok_or_else(|| DmcError::instance_busy("应用时副本文件已变更。"))?;
                        clone_io::replace_file(&formal, rel, &mut source, sha)?;
                    }
                    None => clone_io::unlink(&formal, rel)?,
                }
            }
            clear_pending_op(&formal)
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

fn require_sha(root: &Path, rel: &str, expected: &Option<String>) -> DmcResult<()> {
    if clone_io::sha(root, rel)? != *expected {
        return Err(DmcError::instance_busy("文件在应用副本期间已变更。"));
    }
    Ok(())
}
