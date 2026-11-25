//! 副本三方差异、部分勾选与试跑指纹校验。

use std::{collections::BTreeSet, path::Path};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::storage::clone_io;
use crate::{DmcError, DmcResult, InstanceConfig};

use super::{checked_root, copy, full_status, load_state, CloneState, INSTANCE};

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

/// 从锁内版本与副本元数据构造当前差异。
pub(super) fn build_diff(
    clone: &Path,
    state: &CloneState,
    formal: &Path,
    config: &[u8],
) -> DmcResult<CloneDiffReport> {
    let meta = &state.meta;
    let current = copy::fingerprints(clone, true)?;
    let trial_verified =
        meta.trial_verified && state.verified_fingerprints.as_ref() == Some(&current);
    let (verification_status, warning_zh) = full_status(trial_verified);
    let base = &meta.baseline_fingerprints;
    let paths: BTreeSet<_> = base
        .keys()
        .chain(current.keys())
        .filter(|p| *p != INSTANCE && base.get(*p) != current.get(*p))
        .map(String::as_str)
        .collect();
    let formal_hashes = copy::fingerprints_where(formal, false, |rel| paths.contains(rel))?;
    let entries: Vec<_> = paths
        .into_iter()
        .map(|rel| {
            let old = base.get(rel);
            let new = current.get(rel);
            let formal = formal_hashes.get(rel);
            CloneDiffEntry {
                rel_path: rel.to_owned(),
                kind: match (old, new) {
                    (None, _) => CloneDiffKind::Added,
                    (_, None) => CloneDiffKind::Deleted,
                    _ => CloneDiffKind::Modified,
                },
                base_sha256: old.cloned(),
                clone_sha256: new.cloned(),
                current_formal_sha256: formal.cloned(),
                conflicts_with_formal: formal != old && formal != new,
            }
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
