//! 连续修订段撤回锚点、外部写入断锚与正式实例锁内指纹复核。

use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use dmc_core::security::resolve_in_sandbox;
use dmc_core::storage::{sha256_file_sync, GuardedRollbackOutcome};
use dmc_core::{AppCore, DmcError, DmcResult, ErrorCode, SandboxAccessMode};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// 外部改动导致一键撤回停用时的界面提示。
pub const EXTERNAL_WRITE_HINT: &str =
    "中途检测到你的手动修改，为防误删已停用一键撤回，可去快照历史恢复";

/// 正式实例连续修订段的快捷撤回锚点。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TurnSnapshotRefRecord {
    /// 玩家轮次 ID。
    pub turn_id: String,
    /// 第一笔改动前的轻快照 ID。
    pub snapshot_id: String,
    /// 正式实例 ID。
    pub instance_id: String,
    /// 第一笔 AI 写入前的修订号。
    pub base_rev: u64,
    /// 最后一笔连续 AI 写入后的修订号。
    pub last_rev: u64,
    /// 检测到外部写入后永久停用。
    pub interrupted_by_external_write: bool,
    /// 该轮连续写入已成功通过一键撤回回滚。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub undone: bool,
    /// 目标相对路径的写后 SHA-256。空值表示写后不存在。
    pub target_fingerprints: BTreeMap<String, Option<String>>,
}

/// 供撤回接口使用的锚点别名。
pub type TurnSnapshotRef = TurnSnapshotRefRecord;

/// 每个玩家轮次按正式实例归并 AI 修订段。
#[derive(Clone, Debug)]
pub struct TurnUndoTracker {
    turn_id: String,
    anchors: BTreeMap<String, TurnSnapshotRefRecord>,
}

impl TurnUndoTracker {
    /// 创建一个独立玩家轮次的撤回跟踪器。
    pub fn new(turn_id: impl Into<String>) -> Self {
        Self {
            turn_id: turn_id.into(),
            anchors: BTreeMap::new(),
        }
    }

    /// 记录真实提交的写后修订号与目标指纹，发现断锚后永久停止归并。
    pub fn record_ai_mutation(
        &mut self,
        snapshot_id: &str,
        instance_id: &str,
        before_rev: u64,
        after_rev: u64,
        fingerprints: BTreeMap<String, Option<String>>,
    ) -> &TurnSnapshotRefRecord {
        use std::collections::btree_map::Entry;
        match self.anchors.entry(instance_id.to_owned()) {
            Entry::Vacant(entry) => entry.insert(TurnSnapshotRefRecord {
                turn_id: self.turn_id.clone(),
                snapshot_id: snapshot_id.to_owned(),
                instance_id: instance_id.to_owned(),
                base_rev: before_rev,
                last_rev: after_rev,
                interrupted_by_external_write: before_rev.checked_add(1) != Some(after_rev),
                undone: false,
                target_fingerprints: fingerprints,
            }),
            Entry::Occupied(entry) => {
                let anchor = entry.into_mut();
                if before_rev != anchor.last_rev || before_rev.checked_add(1) != Some(after_rev) {
                    anchor.interrupted_by_external_write = true;
                }
                if !anchor.interrupted_by_external_write {
                    anchor.last_rev = after_rev;
                    anchor.target_fingerprints.extend(fingerprints);
                }
                anchor
            }
        }
    }

    /// 将不能安全归属的实例撤回锚点停用。
    pub(crate) fn interrupt(&mut self, instance_id: &str) {
        if let Some(anchor) = self.anchors.get_mut(instance_id) {
            anchor.interrupted_by_external_write = true;
        }
    }

    /// 遍历本轮所有正式实例的撤回锚点。
    pub(crate) fn anchors(&self) -> impl Iterator<Item = &TurnSnapshotRefRecord> {
        self.anchors.values()
    }

    /// 查找指定实例当前记录的撤回锚点。
    pub fn turn_ref(&self, instance_id: &str) -> Option<&TurnSnapshotRefRecord> {
        self.anchors.get(instance_id)
    }
}

/// 根据当前修订号、运行和事务状态权威判断能否展示快捷撤回。
pub fn can_undo_turn(
    turn_ref: &TurnSnapshotRef,
    instance_mutation_rev: u64,
    instance_busy: bool,
    has_pending_op: bool,
) -> bool {
    !turn_ref.undone
        && !turn_ref.interrupted_by_external_write
        && turn_ref.last_rev == instance_mutation_rev
        && !instance_busy
        && !has_pending_op
}

/// 快捷撤回的执行结果。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum TurnUndoOutcome {
    /// 已完整回滚。
    RolledBack,
    /// 检测到外部修改，快捷撤回已永久停用。
    InterruptedByExternalWrite {
        /// 引导玩家前往快照历史的提示。
        message: String,
    },
}

/// 在正式实例写锁内重新复核当前工作树后执行快捷撤回。
pub async fn execute_turn_undo(
    core: &AppCore,
    turn_ref: &mut TurnSnapshotRefRecord,
) -> DmcResult<TurnUndoOutcome> {
    if turn_ref.undone {
        return Err(DmcError::conflict("该轮改动已撤回，无需重复操作。"));
    }
    if !check_eligibility(core, turn_ref, false).await? {
        return Ok(interrupted(turn_ref));
    }
    let expected = turn_ref.clone();
    let reader = core.clone();
    // 核心在可能的远端暂存前和最终提交前分别调用守卫；实例锁无法阻止外部编辑器改盘。
    let outcome = core
        .rollback_instance_snapshot_guarded(
            &turn_ref.instance_id,
            &turn_ref.snapshot_id,
            false,
            move |root| matches_current_state(&reader, root, &expected),
        )
        .await?;
    Ok(match outcome {
        GuardedRollbackOutcome::RolledBack => {
            turn_ref.undone = true;
            TurnUndoOutcome::RolledBack
        }
        GuardedRollbackOutcome::GuardRejected => interrupted(turn_ref),
    })
}

/// 只读检查会话锚点，包括正式实例与基线快照的文件指纹。
pub(crate) async fn evaluate_can_undo(core: &AppCore, anchor: &TurnSnapshotRef) -> DmcResult<bool> {
    check_eligibility(core, anchor, true).await
}

async fn check_eligibility(
    core: &AppCore,
    anchor: &TurnSnapshotRef,
    verify_files: bool,
) -> DmcResult<bool> {
    if anchor.undone || anchor.interrupted_by_external_write {
        return Ok(false);
    }
    let (core, anchor) = (core.clone(), anchor.clone());
    crate::blocking::run(move || {
        let root = core.instance_dir(&anchor.instance_id)?;
        if !core
            .db()?
            .list_active_for_instance(&anchor.instance_id)?
            .is_empty()
            || root.join(".dmc/pending_op.json").try_exists()?
        {
            return Err(DmcError::instance_busy(
                "实例正在运行或有未完成的写入，暂不能撤回。",
            ));
        }
        if verify_files {
            matches_current_state(&core, &root, &anchor)
        } else {
            revision_matches(&core, &anchor)
        }
    })
    .await
}

fn revision_matches(core: &AppCore, anchor: &TurnSnapshotRef) -> DmcResult<bool> {
    let current = match core.load_instance(&anchor.instance_id) {
        // 已校验实例 ID；无效参数来自读取到的实例配置，缺失或 I/O 错误继续向上传递。
        Err(error) if error.code == ErrorCode::InvalidParams => return Ok(false),
        result => result?,
    };
    Ok(can_undo_turn(anchor, current.mutation_rev, false, false))
}

fn matches_current_state(core: &AppCore, root: &Path, anchor: &TurnSnapshotRef) -> DmcResult<bool> {
    if !revision_matches(core, anchor)? || !fingerprints_match(root, anchor)? {
        return Ok(false);
    }
    match core.snapshot_manager().untouched_snapshot_matches(
        root,
        &anchor.instance_id,
        &anchor.snapshot_id,
        &anchor.target_fingerprints,
    ) {
        Err(err) if err.code == ErrorCode::SandboxViolation => Ok(false),
        result => result,
    }
}

fn interrupted(turn_ref: &mut TurnSnapshotRef) -> TurnUndoOutcome {
    turn_ref.interrupted_by_external_write = true;
    TurnUndoOutcome::InterruptedByExternalWrite {
        message: EXTERNAL_WRITE_HINT.to_owned(),
    }
}

fn fingerprints_match(root: &Path, anchor: &TurnSnapshotRef) -> DmcResult<bool> {
    let canonical_root = root.canonicalize()?;
    for (relative, expected) in &anchor.target_fingerprints {
        let actual = match actual_fingerprint_in(root, &canonical_root, relative) {
            Ok(actual) => actual,
            Err(err) if err.code == ErrorCode::SandboxViolation => return Ok(false),
            Err(err) => return Err(err),
        };
        match (expected, actual) {
            (None, None) => {}
            (Some(expected), Some(actual))
                if expected
                    .strip_prefix("sha256:")
                    .unwrap_or(expected)
                    .eq_ignore_ascii_case(&actual) => {}
            _ => return Ok(false),
        }
    }
    Ok(true)
}

/// 读取受沙盒约束的文件指纹，区分缺失与不可操作的路径。
pub(crate) fn actual_fingerprint(root: &Path, relative: &str) -> DmcResult<Option<String>> {
    actual_fingerprint_in(root, &root.canonicalize()?, relative)
}

fn actual_fingerprint_in(
    root: &Path,
    canonical_root: &Path,
    relative: &str,
) -> DmcResult<Option<String>> {
    let mode = if relative == "instance.toml" {
        SandboxAccessMode::CoreInternal
    } else {
        SandboxAccessMode::PlayerContent
    };
    let path = resolve_in_sandbox(root, relative, mode)?;
    if canonical_root.join(relative) != path {
        return Err(DmcError::sandbox_violation("撤回目标包含链接别名"));
    }
    match fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.is_file() => match sha256_file_sync(&path) {
            Ok(digest) => Ok(Some(digest)),
            Err(err) if err.code == ErrorCode::NotFound => Ok(None),
            Err(err) => Err(err),
        },
        Ok(_) => Err(DmcError::sandbox_violation("撤回目标已被替换为非普通文件")),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err.into()),
    }
}
