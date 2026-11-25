//! Authoritative instance metadata (`instance.toml`), baseline fingerprint CAS, recoverable
//! `.deleting-*` cleanup, and `spawn_blocking` non-blocking mutations.
//! 单源真值实例存储：提供修订号+基线 SHA-256 双重乐观并发校验、半残删除恢复与阻塞池事务。

mod journal;
mod listing;

use std::fs;
use std::rc::Rc;
use std::sync::Arc;

use chrono::Utc;
use uuid::Uuid;

pub use self::listing::{BrokenInstanceDiagnostic, InstanceListOutcome};

use self::journal::{
    cleanup_single_tombstone, decode, fingerprint, optional_read_journal, read_backup,
    require_idle, snapshot, sweep_pending_deletions, tombstone_names, Journal,
    PendingInstanceDeletion, ARCHIVE, CONFIG, KIND, MAX_INSTANCE_TOML_BYTES, PENDING,
};
use super::{locks::validate_id, metadata_dir::MetadataDir, AppDb, FsPaths, InstanceLockManager};
use crate::error::{DmcError, DmcResult, ErrorCode};
use crate::types::InstanceConfig;

/// Computes the lowercase hex SHA-256 fingerprint of raw `instance.toml` bytes.
pub fn compute_toml_fingerprint(bytes: &[u8]) -> String {
    fingerprint(bytes)
}

#[derive(Debug, Clone)]
pub struct InstanceStore {
    pub(super) paths: FsPaths,
    pub(super) db: Arc<AppDb>,
}

impl InstanceStore {
    /// Initialize the data layout. The caller holds the app-wide writer lock for its session.
    pub fn new(paths: FsPaths, db: Arc<AppDb>) -> DmcResult<Self> {
        paths.ensure_data_dirs()?;
        Ok(Self { paths, db })
    }

    pub(super) fn base(&self) -> DmcResult<Rc<MetadataDir>> {
        let data = Rc::new(MetadataDir::open(&self.paths.data_root)?);
        Ok(Rc::new(data.child("instances")?))
    }

    pub(super) fn dir(&self, id: &str) -> DmcResult<Rc<MetadataDir>> {
        validate_id(id)?;
        Ok(Rc::new(self.base()?.child(id)?))
    }

    /// Checks whether `<DataRoot>/instances/<id>/.dmc/pending_op.json` exists.
    ///
    /// Launch paths MUST call this under the instance lock before registering `STARTING`
    /// so an interrupted write transaction cannot launch or block its own recovery (A2).
    pub fn has_pending_op(&self, id: &str) -> DmcResult<bool> {
        let instance = self.dir(id)?;
        match instance.child(".dmc") {
            Ok(meta) => meta.has_file(PENDING),
            Err(err) if err.code == ErrorCode::NotFound => Ok(false),
            Err(err) => Err(err),
        }
    }

    /// Returns `INSTANCE_BUSY` if the instance currently holds a residual `pending_op.json`.
    pub fn require_no_pending_op(&self, id: &str) -> DmcResult<()> {
        if self.has_pending_op(id)? {
            return Err(DmcError::instance_busy(
                "Instance has an unfinished operation; run recovery first",
            ));
        }
        Ok(())
    }

    pub fn load_instance(&self, id: &str) -> DmcResult<InstanceConfig> {
        Ok(self.load_instance_with_fingerprint(id)?.0)
    }

    /// Loads `instance.toml` and returns `(config, raw_toml_sha256_hex)` so callers can detect
    /// external hand-edits that did not increment `mutation_rev` (A9).
    pub fn load_instance_with_fingerprint(&self, id: &str) -> DmcResult<(InstanceConfig, String)> {
        let bytes = self
            .dir(id)?
            .read_bounded(CONFIG, MAX_INSTANCE_TOML_BYTES)?;
        let config = decode(&bytes, id)?;
        let sha256 = fingerprint(&bytes);
        Ok((config, sha256))
    }

    /// Loads `instance.toml` from an existing isolated clone `<DataRoot>/clones/<clone_id>`
    /// after validating `clone_id` as a safe non-symlink directory component (A1, A6).
    pub fn load_clone_with_fingerprint(
        &self,
        clone_id: &str,
    ) -> DmcResult<(InstanceConfig, String)> {
        validate_id(clone_id)?;
        let data = Rc::new(MetadataDir::open(&self.paths.data_root)?);
        let clones = Rc::new(data.child("clones")?);
        let clone_dir = clones.child(clone_id)?;
        let bytes = clone_dir.read_bounded(CONFIG, MAX_INSTANCE_TOML_BYTES)?;
        let text = std::str::from_utf8(&bytes)
            .map_err(|_| DmcError::invalid_params("Non-UTF8 clone instance.toml"))?;
        let config: InstanceConfig = toml::from_str(text)
            .map_err(|_| DmcError::invalid_params("Invalid clone instance.toml"))?;
        config.validate()?;
        Ok((config, fingerprint(&bytes)))
    }

    pub async fn create_instance(&self, config: &InstanceConfig) -> DmcResult<()> {
        config.validate()?;
        let guard = InstanceLockManager
            .acquire_for_write(&config.id, &self.db)
            .await?;
        if config.mutation_rev != 0 {
            return Err(DmcError::invalid_params(
                "A new instance must start at revision zero",
            ));
        }
        let store = self.clone();
        let config = config.clone();
        tokio::task::spawn_blocking(move || {
            let _guard = guard;
            store.create_instance_sync(&config)
        })
        .await
        .map_err(|err| DmcError::internal(format!("Create instance task failed: {err}")))?
    }

    fn create_instance_sync(&self, config: &InstanceConfig) -> DmcResult<()> {
        let base = self.base()?;
        let staging = format!(".creating-{}", Uuid::new_v4());
        base.mkdir(&staging)?;
        let result = (|| {
            let instance = Rc::new(base.child(&staging)?);
            instance.mkdir(".dmc")?;
            let meta = Rc::new(instance.child(".dmc")?);
            for name in ["snapshots", "sessions", "game_logs"] {
                meta.mkdir(name)?;
            }
            for name in [
                "mods",
                "config",
                "defaultconfigs",
                "kubejs",
                "datapacks",
                "resourcepacks",
                "shaderpacks",
                "screenshots",
                "saves",
                "logs",
                "crash-reports",
            ] {
                instance.mkdir(name)?;
            }
            instance.replace(CONFIG, toml::to_string_pretty(config)?.as_bytes())
        })();
        let result = result.and_then(|()| base.publish(&staging, &config.id));
        if result.is_err() {
            let _ = fs::remove_dir_all(self.paths.instances_dir().join(&staging));
        }
        result
    }

    /// Reject stale caller revisions, capture the previous on-disk document and increment once.
    /// The caller's revision advances only after the transaction completes.
    pub async fn save_instance_atomic(&self, config: &mut InstanceConfig) -> DmcResult<()> {
        self.save_instance_with_fingerprint(config, None)
            .await
            .map(|_| ())
    }

    /// Atomically saves `instance.toml` while verifying both `mutation_rev` and optional baseline
    /// raw TOML SHA-256 fingerprint (`expected_toml_sha256`), returning the new TOML SHA-256 (A9).
    pub async fn save_instance_with_fingerprint(
        &self,
        config: &mut InstanceConfig,
        expected_toml_sha256: Option<&str>,
    ) -> DmcResult<String> {
        config.validate()?;
        let guard = InstanceLockManager
            .acquire_for_write(&config.id, &self.db)
            .await?;
        let store = self.clone();
        let candidate = config.clone();
        let expected_fp = expected_toml_sha256.map(|s| s.trim().to_owned());

        let (next_rev, new_fp) = tokio::task::spawn_blocking(move || {
            let _guard = guard;
            store.save_instance_sync(&candidate, expected_fp.as_deref())
        })
        .await
        .map_err(|err| DmcError::internal(format!("Save instance task failed: {err}")))??;

        config.mutation_rev = next_rev;
        Ok(new_fp)
    }

    fn save_instance_sync(
        &self,
        config: &InstanceConfig,
        expected_toml_sha256: Option<&str>,
    ) -> DmcResult<(u64, String)> {
        let instance = self.dir(&config.id)?;
        let meta = instance.ensure_child(".dmc")?;
        require_idle(&meta)?;
        let old = instance.read_bounded(CONFIG, MAX_INSTANCE_TOML_BYTES)?;
        let current = decode(&old, &config.id)?;
        if config.mutation_rev != current.mutation_rev {
            return Err(DmcError::new(
                ErrorCode::CloneBaseConflict,
                "Instance revision has changed",
            ));
        }
        if let Some(expected_fp) = expected_toml_sha256 {
            let actual_fp = fingerprint(&old);
            if !actual_fp.eq_ignore_ascii_case(expected_fp) {
                return Err(DmcError::new(
                    ErrorCode::CloneBaseConflict,
                    "Instance configuration file was modified externally since it was loaded",
                ));
            }
        }
        let mut next = config.clone();
        next.mutation_rev = current
            .mutation_rev
            .checked_add(1)
            .ok_or_else(|| DmcError::internal("Instance revision overflow"))?;
        let new = toml::to_string_pretty(&next)?;
        if new.len() as u64 > MAX_INSTANCE_TOML_BYTES {
            return Err(DmcError::invalid_params(
                "Encoded instance.toml exceeds 4 MiB limit",
            ));
        }
        let pending = snapshot(&meta, current.mutation_rev, &old, new.as_bytes())?;
        let new_fp = pending.items[0].expected_new_sha256.clone();
        meta.replace(PENDING, &serde_json::to_vec(&pending)?)?;
        instance.replace(CONFIG, new.as_bytes())?;
        meta.unlink(PENDING)?;
        Ok((next.mutation_rev, new_fp))
    }

    /// Recover an interrupted metadata save under the write lock. Other operation journals
    /// belong to their respective recovery services and continue to block writes.
    pub async fn recover_instance_config(&self, id: &str) -> DmcResult<bool> {
        let guard = InstanceLockManager.acquire_for_write(id, &self.db).await?;
        let store = self.clone();
        let id = id.to_owned();
        tokio::task::spawn_blocking(move || {
            let _guard = guard;
            store.recover_instance_config_sync(&id)
        })
        .await
        .map_err(|err| DmcError::internal(format!("Recover instance task failed: {err}")))?
    }

    fn recover_instance_config_sync(&self, id: &str) -> DmcResult<bool> {
        let instance = self.dir(id)?;
        let meta = instance.ensure_child(".dmc")?;
        let Some(bytes) = optional_read_journal(&meta, PENDING)? else {
            return Ok(false);
        };
        let pending: Journal = serde_json::from_slice(&bytes)
            .map_err(|_| DmcError::instance_busy("Unrecognized operation journal"))?;
        let [item] = pending.items.as_slice() else {
            return Err(DmcError::instance_busy("Unexpected journal items"));
        };
        let snap_id = Uuid::parse_str(&pending.pre_snapshot_id)
            .map_err(|_| DmcError::invalid_params("Invalid snapshot id"))?
            .to_string();
        if pending.op_kind != KIND
            || item.rel_path != CONFIG
            || !item.existed_before
            || item.old_backup_ref != ARCHIVE
        {
            return Err(DmcError::instance_busy(
                "Pending operation requires its own recovery service",
            ));
        }
        let snaps = Rc::new(meta.child("snapshots")?);
        let snap = snaps.child(&snap_id)?;
        let backup = read_backup(&snap)?;
        if fingerprint(&backup) != item.old_sha256 {
            return Err(DmcError::rollback_missing_files(
                "Instance metadata backup fingerprint mismatch",
            ));
        }
        decode(&backup, id)?;
        let current = fingerprint(&instance.read_bounded(CONFIG, MAX_INSTANCE_TOML_BYTES)?);
        if current != item.old_sha256 {
            if current != item.expected_new_sha256 {
                return Err(DmcError::instance_busy(
                    "Instance metadata changed since the interrupted save",
                ));
            }
            instance.replace(CONFIG, &backup)?;
        }
        meta.unlink(PENDING)?;
        Ok(true)
    }

    /// Destructive primitive for the trusted desktop dispatcher **after** human L3 approval.
    pub async fn delete_instance_dir(&self, id: &str) -> DmcResult<()> {
        let guard = InstanceLockManager.acquire_for_delete(id, &self.db).await?;
        let store = self.clone();
        let id = id.to_owned();
        tokio::task::spawn_blocking(move || {
            let _guard = guard;
            store.delete_instance_dir_sync(&id)
        })
        .await
        .map_err(|err| DmcError::internal(format!("Delete instance task failed: {err}")))?
    }

    fn delete_instance_dir_sync(&self, id: &str) -> DmcResult<()> {
        let base = self.base()?;
        {
            let dir = Rc::new(base.child(id)?);
            decode(&dir.read_bounded(CONFIG, MAX_INSTANCE_TOML_BYTES)?, id)?;
            require_idle(dir.ensure_child(".dmc")?.as_ref())?;
        }
        let (tomb_dir, marker_name) = tombstone_names(Uuid::new_v4());
        let record = PendingInstanceDeletion {
            tomb_dir: tomb_dir.clone(),
            original_id: id.to_owned(),
            created_at: Utc::now().to_rfc3339(),
        };
        base.replace(&marker_name, &serde_json::to_vec(&record)?)?;
        if let Err(err) = base.rename(id, &tomb_dir) {
            let _ = base.unlink(&marker_name);
            return Err(err);
        }
        cleanup_single_tombstone(
            &self.paths.instances_dir(),
            &base,
            id,
            &tomb_dir,
            &marker_name,
        )
    }

    /// Sweeps verified `.deleting-<uuid>.json` deletion records left behind by an interrupted delete.
    /// Call while holding `AppLock` during startup or maintenance (A11).
    pub fn recover_pending_deletions(&self) -> DmcResult<usize> {
        let base = self.base()?;
        sweep_pending_deletions(&self.paths.instances_dir(), &base)
    }

    /// Async wrapper running [`Self::recover_pending_deletions`] on Tokio's blocking pool.
    pub async fn recover_pending_deletions_async(&self) -> DmcResult<usize> {
        let store = self.clone();
        tokio::task::spawn_blocking(move || store.recover_pending_deletions())
            .await
            .map_err(|err| {
                DmcError::internal(format!("Recover pending deletions task failed: {err}"))
            })?
    }
}

#[cfg(test)]
#[path = "../tests/instances.rs"]
mod tests;
