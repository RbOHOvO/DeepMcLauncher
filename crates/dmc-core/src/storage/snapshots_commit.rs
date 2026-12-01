//! Stage and journal a rollback while holding the instance and trash guards.

use super::*;

impl SnapshotManager {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn commit_rollback(
        &self,
        root: &Path,
        instance_id: &str,
        desired: &SnapshotManifest,
        mut configs: Configs,
        plan: &RollbackPreflight,
        trash: &TrashStore,
        staged: Option<&DownloadStage>,
        expected_rev: Option<u64>,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> DmcResult<()> {
        for entry in desired.mods.iter().chain(&desired.packs) {
            if plan.downloadable_from_remote.contains(&entry.rel_path) {
                DownloadStage::open_required(staged, &entry.sha256)?;
            }
        }
        let current = target(root, INSTANCE, false)?.read(MAX_CONFIG_BYTES)?;
        let (base, _) = instance_config(&current, instance_id)?;
        snapshots_guard::require_revision(base, expected_rev)?;
        let (_, mut metadata) = instance_config(&configs[INSTANCE], instance_id)?;
        let revision = i64::try_from(base)
            .ok()
            .and_then(|rev| rev.checked_add(1))
            .ok_or_else(|| DmcError::invalid_params("Instance revision overflow"))?;
        metadata.insert("mutation_rev".to_owned(), toml::Value::Integer(revision));
        configs.insert(
            INSTANCE.to_owned(),
            toml::to_string_pretty(&metadata)?.into_bytes(),
        );
        let before = if desired.schema_version == METADATA_ONLY_SCHEMA {
            let id = uuid::Uuid::new_v4().to_string();
            let mut before = crate::storage::snapshots_io::metadata_manifest(
                &id,
                base,
                chrono::Utc::now().timestamp(),
                &current,
            );
            before.op_kind = "rollback_snapshot".into();
            before.configs.clear();
            crate::storage::snapshots_io::publish_snapshot(
                &BoundDir::open(root)?,
                &mut before,
                &[INSTANCE.to_owned()],
            )?;
            before
        } else {
            self.create_snapshot(root, base, "rollback_snapshot", &BTreeMap::new())?
        };
        if before
            .configs
            .iter()
            .find(|e| e.rel_path == INSTANCE)
            .map(|e| &e.sha256)
            != Some(&fingerprint(&current))
        {
            return Err(DmcError::instance_busy(
                "Instance metadata changed during rollback",
            ));
        }
        let mut items = Vec::new();
        let old_mods: BTreeMap<_, _> = before
            .mods
            .iter()
            .chain(&before.packs)
            .map(|e| (e.rel_path.as_str(), e))
            .collect();
        let mut old: BTreeMap<_, _> = before
            .configs
            .iter()
            .map(|e| (e.rel_path.as_str(), &e.sha256))
            .collect();
        old.extend(
            before
                .mods
                .iter()
                .chain(&before.packs)
                .map(|e| (e.rel_path.as_str(), &e.sha256)),
        );
        let mut new: BTreeMap<_, _> = configs
            .iter()
            .map(|(path, data)| (path.as_str(), fingerprint(data)))
            .collect();
        new.extend(
            desired
                .mods
                .iter()
                .chain(&desired.packs)
                .map(|e| (e.rel_path.as_str(), e.sha256.clone())),
        );
        let paths: BTreeSet<_> = old.keys().chain(new.keys()).copied().collect();
        for rel in paths
            .into_iter()
            .filter(|p| *p != INSTANCE)
            .chain([INSTANCE])
        {
            if (!tracks_absence(desired.schema_version, rel) && !new.contains_key(rel))
                || plan.missing_local_files.iter().any(|p| p == rel)
            {
                continue;
            }
            let old_sha256 = old.get(rel).map(|sha| (*sha).clone());
            let expected_new_sha256 = new.get(rel).cloned();
            if old_sha256 == expected_new_sha256 {
                continue;
            }
            let backup = if let Some(entry) = old_mods.get(rel) {
                let (mut file, _) = open_target(root, rel)?.ok_or_else(|| {
                    DmcError::instance_busy("Mod changed during rollback preparation")
                })?;
                Some(trash.backup(instance_id, entry, &mut file)?)
            } else {
                old_sha256.as_ref().map(|_| format!("{ARCHIVE}::{rel}"))
            };
            items.push(PendingOpItem {
                rel_path: rel.to_owned(),
                existed_before: old_sha256.is_some(),
                old_backup_ref: backup,
                old_sha256,
                expected_new_sha256,
            });
        }
        let journal = PendingOpJournal {
            pre_snapshot_id: before.snapshot_id,
            created_at: before.created_at,
            op_kind: before.op_kind,
            items,
        };
        // Stage renamed local sources before replacing or removing any tracked path.
        let local: BTreeMap<_, _> = old_mods
            .values()
            .map(|entry| (entry.sha256.as_str(), *entry))
            .collect();
        for entry in desired.mods.iter().chain(&desired.packs) {
            if old.get(entry.rel_path.as_str()).copied() == Some(&entry.sha256) {
                continue;
            }
            if plan.missing_local_files.contains(&entry.rel_path)
                || plan.downloadable_from_remote.contains(&entry.rel_path)
                || trash.verified_blob(&entry.sha256)?.is_some()
            {
                continue;
            }
            let source = local
                .get(entry.sha256.as_str())
                .ok_or_else(|| DmcError::instance_busy("Rollback source disappeared"))?;

            let (mut file, _) = open_target(root, &source.rel_path)?
                .ok_or_else(|| DmcError::instance_busy("Rollback source disappeared"))?;
            trash.backup(instance_id, source, &mut file)?;
        }
        if cancel.is_cancelled() {
            return Err(DmcError::cancelled("Snapshot rollback cancelled"));
        }
        write_pending_op(root, &journal)?;
        for item in &journal.items {
            let rel = &item.rel_path;
            if current_sha(root, rel)? != item.old_sha256 {
                return Err(DmcError::instance_busy(
                    "Instance file changed during rollback",
                ));
            }
            let target = target(root, rel, item.expected_new_sha256.is_some())?;
            if let Some(data) = configs.get(rel) {
                target.replace(data)?;
            } else if let Some(sha) = &item.expected_new_sha256 {
                let mut source = match trash.verified_blob(sha)? {
                    Some((_, file)) => file,
                    None => DownloadStage::open_required(staged, sha)?,
                };
                copy_verified(&target, &mut source, sha)?;
            } else {
                target.unlink()?;
            }
        }
        clear_pending_op(root)
    }
}
