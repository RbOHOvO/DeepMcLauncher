//! Journal verified backups and publish changes through their original directory handles.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::Write;
use std::path::Path;

use super::{require_sha, snapshot_contains, Change, Mutation, Replacement, INSTANCE};
use crate::error::{DmcError, DmcResult};
use crate::storage::dir_handle::{BoundDir, BoundTarget};
use crate::storage::{PendingOpItem, PendingOpJournal, SnapshotManifest, SnapshotModEntry};

impl Mutation<'_> {
    pub(super) fn publish(
        &self,
        bound: &BoundDir,
        kind: &str,
        snapshot: &SnapshotManifest,
        changes: &[Change],
        mut original_targets: BTreeMap<String, Option<BoundTarget>>,
    ) -> DmcResult<()> {
        let _trash_guard = self.trash.lock()?;
        let mut journal = PendingOpJournal {
            pre_snapshot_id: snapshot.snapshot_id.clone(),
            op_kind: kind.into(),
            created_at: snapshot.created_at,
            items: Vec::with_capacity(changes.len()),
        };
        let mut targets = BTreeMap::new();
        let renamed_sources: BTreeSet<_> = changes
            .iter()
            .filter_map(|change| match &change.new {
                Some(Replacement::Rename(source, _)) => Some(source.as_str()),
                _ => None,
            })
            .collect();
        for change in changes {
            let target = match original_targets.remove(&change.rel).flatten() {
                Some(target) => target,
                None => bound.target(Path::new(&change.rel), change.new.is_some())?,
            };
            require_sha(target.sha()?, &change.old)?;
            let old_backup_ref = match &change.old {
                Some(sha) if snapshot_contains(snapshot, &change.rel, sha) => {
                    Some(format!("configs.tar.zst::{}", change.rel))
                }
                Some(sha) => {
                    if change.new.is_none() && !renamed_sources.contains(change.rel.as_str()) {
                        self.trash.require_retirement_volume(&target)?;
                    }
                    Some(self.backup(change, &target, sha)?)
                }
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
        let instance_old_sha = journal
            .items
            .last()
            .ok_or_else(|| DmcError::internal("Missing instance TOML journal entry"))?
            .old_sha256
            .clone();
        require_sha(targets[INSTANCE].sha()?, &instance_old_sha)?;
        pending.write_pending(&journal)?;
        self.apply_changes(changes, &targets, &journal, &renamed_sources)?;
        pending.unlink()
    }

    fn apply_changes(
        &self,
        changes: &[Change],
        targets: &BTreeMap<&str, BoundTarget>,
        journal: &PendingOpJournal,
        renamed_sources: &BTreeSet<&str>,
    ) -> DmcResult<()> {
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
                None if renamed_sources.contains(change.rel.as_str()) => {}
                None => {
                    if let Some(backup) = item
                        .old_backup_ref
                        .as_deref()
                        .filter(|s| s.starts_with("trash/blobs/"))
                    {
                        self.trash.retire_file(dest, backup)?;
                    } else {
                        dest.unlink()?;
                    }
                }
            }
        }
        Ok(())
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
