//! 暂存副本变更文件，并以当前保留配置和实际暂存字节复核归档预算。

use std::collections::BTreeMap;
use std::path::Path;

use crate::storage::dir_handle::{prepared::PreparedChange, BoundDir};
use crate::storage::snapshot_budget::{self, config_path, config_paths, config_size};
use crate::storage::{clone_io, PendingOpJournal};
use crate::{DmcError, DmcResult};

use super::{CloneDiffEntry, INSTANCE};

/// 暂存所有替换文件，写入并同步完成后才返回可发布的目标。
pub(super) fn prepare_files(
    formal: &BoundDir,
    clone: &Path,
    journal: &PendingOpJournal,
    next_config: &[u8],
) -> DmcResult<BTreeMap<String, PreparedChange>> {
    let stage = formal.child(".dmc", false)?;
    journal
        .items
        .iter()
        .map(|item| {
            let rel = &item.rel_path;
            let dest = formal.target(Path::new(rel), item.expected_new_sha256.is_some())?;
            let change = match item.expected_new_sha256.as_deref() {
                Some(sha) if rel == INSTANCE => {
                    PreparedChange::replacement(&stage, dest, next_config, sha)?
                }
                Some(sha) => {
                    let (source, _) = clone_io::open(clone, rel)?
                        .ok_or_else(|| DmcError::instance_busy("应用时副本文件已变更。"))?;
                    PreparedChange::replacement(&stage, dest, source, sha)?
                }
                None => PreparedChange::deletion(dest),
            };
            Ok((rel.clone(), change))
        })
        .collect()
}

/// 复核所选文件指纹与差异生成时一致。
pub(super) fn require_sha(root: &Path, rel: &str, expected: &Option<String>) -> DmcResult<()> {
    if clone_io::sha(root, rel)? != *expected {
        return Err(DmcError::instance_busy("文件在应用副本期间已变更。"));
    }
    Ok(())
}

/// 按保留文件与选中替换共同计算实际归档大小。
pub(super) fn check_post_merge_budget(
    formal: &Path,
    changes: &[&CloneDiffEntry],
    next_config_size: u64,
    replacement_size: impl Fn(&str) -> DmcResult<u64>,
) -> DmcResult<()> {
    let replacements: BTreeMap<_, _> = changes
        .iter()
        .filter(|entry| config_path(&entry.rel_path))
        .map(|entry| (entry.rel_path.as_str(), entry.clone_sha256.is_some()))
        .collect();
    let retained_paths = config_paths(formal)?;
    let retained = retained_paths
        .iter()
        .map(String::as_str)
        .filter(|rel| *rel != INSTANCE && !replacements.contains_key(rel))
        .map(|rel| Ok((rel, config_size(formal, rel)?)));
    let updates = replacements
        .iter()
        .filter(|(_, present)| **present)
        .map(|(&rel, _)| Ok((rel, replacement_size(rel)?)));
    let sizes = retained
        .chain(updates)
        .chain([Ok((INSTANCE, next_config_size))])
        .collect::<DmcResult<Vec<_>>>()?;
    snapshot_budget::check_config_archive(sizes)
}

#[cfg(test)]
#[path = "apply_files_tests.rs"]
mod tests;
