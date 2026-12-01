//! Journal-first, no-overwrite renames and fingerprint validation for partial recovery.

use super::state::{BisectStateV1, Files, Mask, PendingRename};
use crate::storage::dir_handle::BoundChildKind;
use crate::{content::mods::mod_rel, storage::clone_io, DmcError, DmcResult};
use std::path::Path;

pub(super) fn validate_original(files: &Files, active: &Mask) -> DmcResult<()> {
    for path in active {
        let name = path.strip_prefix("mods/").unwrap_or_default();
        if !name.to_ascii_lowercase().ends_with(".jar")
            || mod_rel(name)? != *path
            || !files.contains_key(path)
        {
            return Err(DmcError::conflict("二分目标必须属于扫描到的外层 JAR。"));
        }
        let disabled = format!("{path}.disabled");
        if files.contains_key(&disabled) {
            return Err(DmcError::conflict("启用与禁用的模组文件重名。"));
        }
    }
    Ok(())
}

fn changed() -> DmcError {
    DmcError::conflict("副本文件或模组启用状态已改变，请检查副本。")
}

fn location(path: &str, enabled: bool) -> String {
    if enabled {
        path.to_owned()
    } else {
        format!("{path}.disabled")
    }
}

/// Identity and location are checked separately so partially applied transactions can be recovered.
pub(super) fn observed_mask(state: &BisectStateV1, files: &Files) -> DmcResult<Mask> {
    validate_original(&state.original_files, &state.original_enabled)?;
    if files.len() != state.original_files.len() {
        return Err(changed());
    }
    let mut actual = Mask::new();
    for (path, sha) in &state.original_files {
        if !state.original_enabled.contains(path) {
            if files.get(path) != Some(sha) {
                return Err(changed());
            }
            continue;
        }
        let disabled = location(path, false);
        match (files.get(path), files.get(&disabled)) {
            (Some(hash), None) if hash == sha => {
                actual.insert(path.clone());
            }
            (None, Some(hash)) if hash == sha => {}
            _ => return Err(changed()),
        }
    }
    if let Some(pending) = &state.pending {
        for path in &state.original_enabled {
            let old = pending.old.contains(path);
            let new = pending.new.contains(path);
            if old == new && actual.contains(path) != old {
                return Err(changed());
            }
        }
    } else if state.enabled != actual {
        return Err(changed());
    }
    Ok(actual)
}

pub(super) fn apply_mask(
    root: &Path,
    state: &mut BisectStateV1,
    target: Mask,
    current: &Files,
    resetting: bool,
) -> DmcResult<()> {
    let old = observed_mask(state, current)?;
    if !target.is_subset(&state.original_enabled) {
        return Err(changed());
    }
    if old != target {
        let mods = clone_io::bound_mods(root)?;
        for path in old.symmetric_difference(&target) {
            let name = path.strip_prefix("mods/").ok_or_else(changed)?;
            let dest = location(name, target.contains(path));
            if !matches!(mods.open_child_entry(&dest)?, BoundChildKind::Missing) {
                return Err(DmcError::conflict("启用与禁用的模组文件重名。"));
            }
        }
    }
    state.pending = Some(PendingRename {
        old: old.clone(),
        new: target.clone(),
    });
    state.save(root)?;
    for path in old.symmetric_difference(&target) {
        let from = location(path, old.contains(path));
        let to = location(path, target.contains(path));
        if clone_io::sha(root, &from)?.as_ref() != state.original_files.get(path) {
            return Err(changed());
        }
        clone_io::rename_mod(root, &from, &to)?;
    }
    let after = super::super::copy::fingerprints(root, true)?;
    if observed_mask(state, &after)? != target {
        return Err(changed());
    }
    if resetting {
        // Keep the journal pending until verification invalidation and metadata removal succeed.
        return Ok(());
    }
    state.enabled = target;
    state.pending = None;
    state.save(root)
}
