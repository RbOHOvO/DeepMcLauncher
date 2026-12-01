//! Retire validated clones and finish interrupted disposal on retry or startup.

use std::path::Path;

use super::{load_state, validate_clone_id, CloneState, MAX_META_BYTES, META};
use crate::storage::dir_handle::{BoundChildKind, BoundDir};
use crate::{DmcError, DmcResult};

pub(super) fn discard(data: &Path, id: &str) -> DmcResult<()> {
    let clones = BoundDir::open_trusted_root(data)?.child("clones", false)?;
    if clones.open_subdir(Path::new(id))?.is_some() {
        let (root, _) = load_state(data, id)?;
        return destroy(&root);
    }
    cleanup(&clones, id)
}

pub(super) fn destroy(root: &Path) -> DmcResult<()> {
    let parent = root
        .parent()
        .ok_or_else(|| DmcError::sandbox_violation("Missing clone parent"))?;
    let id = root
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| DmcError::sandbox_violation("Invalid clone name"))?;
    validate_clone_id(id)?;
    let clones = BoundDir::open_trusted_root(parent)?;
    if clones.open_subdir(Path::new(id))?.is_some() {
        clones.publish_child(id, &format!(".discarding-{id}"))?;
        clones.sync()?;
    }
    cleanup(&clones, id)
}

fn cleanup(clones: &BoundDir, id: &str) -> DmcResult<()> {
    let name = format!(".discarding-{id}");
    let Some(dir) = clones.open_subdir(Path::new(&name))? else {
        return Ok(());
    };
    let marker = dir.try_clone()?.file(Path::new(META))?;
    if marker.open()?.is_none() {
        // A crash can occur between the last unlink and the final rmdir.
        if dir.sorted_entry_names()?.is_empty() {
            drop(marker);
            return clones.remove_empty_child(&name, dir);
        }
        return Err(DmcError::sandbox_violation(
            "Nonempty disposal directory has no clone identity",
        ));
    }
    let state: CloneState = serde_json::from_slice(&marker.read_bounded(MAX_META_BYTES)?)?;
    drop(marker);
    if state.meta.schema_version != 1 || state.meta.clone_id != id {
        return Err(DmcError::sandbox_violation(
            "Clone disposal identity mismatch",
        ));
    }
    prepare_cleanup(&dir)?;
    clones.remove_marked_child(&name, dir, META)
}

// Trial JVMs can create links and read-only files. Remove just those obstacles through
// their bound parent, then let remove_marked_child perform identity-checked deletion.
fn prepare_cleanup(dir: &BoundDir) -> DmcResult<()> {
    for name in dir.sorted_entry_names()? {
        match dir.open_child_entry(&name)? {
            BoundChildKind::Dir(child) => prepare_cleanup(&child)?,
            #[cfg(windows)]
            BoundChildKind::File(file, _) => {
                let mut perms = file.metadata()?.permissions();
                if perms.readonly() {
                    perms.set_readonly(false);
                    file.set_permissions(perms)?;
                }
            }
            BoundChildKind::SkippedLink | BoundChildKind::Special => {
                #[cfg(windows)]
                if std::fs::symlink_metadata(dir.path().join(&name))?.is_dir() {
                    dir.verify()?;
                    std::fs::remove_dir(dir.path().join(name))?;
                    continue;
                }
                dir.try_clone()?.file(Path::new(&name))?.unlink()?;
            }
            _ => {}
        }
    }
    Ok(())
}

pub(crate) fn sweep_discarded(data: &Path) -> DmcResult<()> {
    let Some(clones) = BoundDir::open_trusted_root(data)?.open_subdir(Path::new("clones"))? else {
        return Ok(());
    };
    for name in clones.sorted_entry_names()? {
        let Some(id) = name
            .strip_prefix(".discarding-")
            .filter(|id| validate_clone_id(id).is_ok())
        else {
            continue;
        };
        if let Err(err) = cleanup(&clones, id) {
            tracing::warn!(code = %err.code, "Retired clone cleanup deferred");
        }
    }
    Ok(())
}
