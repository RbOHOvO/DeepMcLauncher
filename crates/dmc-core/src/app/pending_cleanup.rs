//! Quarantine failed imports and retry deletion only for authenticated, DataRoot-local tombstones.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::AppCore;
use crate::storage::dir_handle::BoundDir;
use crate::storage::instances::InstanceIdentity;
use crate::storage::{launch_trust::trust_key, AppDb};
use crate::{DmcError, DmcResult};

/// Legacy ID/fingerprint records cannot establish ownership and are never replayed.
const QUEUE: &str = "core:import_cleanup_tombstones:v2";
const PREFIX: &str = ".cleanup-tombstone-";
const MARKER: &str = ".cleanup-nonce";
static QUEUE_LOCK: Mutex<()> = Mutex::new(());

#[derive(Serialize, Deserialize)]
struct PendingCleanupRecord {
    canonical_data_root: PathBuf,
    tombstone_name: String,
    marker_nonce: Uuid,
}

impl PendingCleanupRecord {
    fn remove(&self, root: &BoundDir, instances: &BoundDir) -> DmcResult<()> {
        let private_id = self
            .tombstone_name
            .strip_prefix(PREFIX)
            .and_then(|id| Uuid::parse_str(id).ok());
        if self.canonical_data_root != root.path()
            || !private_id.is_some_and(|id| self.tombstone_name == format!("{PREFIX}{id}"))
        {
            return Err(DmcError::conflict(
                "Cleanup record does not own this directory",
            ));
        }
        let Some(tomb) = instances.open_subdir(Path::new(&self.tombstone_name))? else {
            return Ok(());
        };
        let nonce = tomb.target(Path::new(MARKER), false)?.read_bounded(36)?;
        if nonce != self.marker_nonce.to_string().as_bytes() {
            return Err(DmcError::conflict("Import cleanup marker has changed"));
        }
        instances.remove_marked_child(&self.tombstone_name, tomb, MARKER)
    }
}

fn load_queue(db: &AppDb) -> DmcResult<Vec<PendingCleanupRecord>> {
    Ok(match db.get(QUEUE)? {
        Some(raw) => serde_json::from_str(&raw)?,
        None => Vec::new(),
    })
}

fn save_queue(db: &AppDb, queue: &[PendingCleanupRecord]) -> DmcResult<()> {
    if queue.is_empty() {
        db.consume_once(QUEUE)?;
        return Ok(());
    }
    db.set_with_ttl(QUEUE, &serde_json::to_string(queue)?, None)
}

impl AppCore {
    /// Take ownership under the deletion lock before attempting recursive removal.
    pub(crate) async fn cleanup_failed_import(
        &self,
        id: &str,
        identity: InstanceIdentity,
    ) -> DmcResult<()> {
        let guard = self
            .instance_locks()
            .acquire_for_delete(id, self.db()?)
            .await?;
        let core = self.clone();
        let id = id.to_owned();
        tokio::task::spawn_blocking(move || {
            let _guard = guard;
            let paths = core.paths()?;
            let root = BoundDir::open_trusted_root(&paths.data_root)?;
            let instances = root.child("instances", false)?;
            let instance = instances.child(&id, false)?;
            identity.verify_at(&instance)?;
            let record = PendingCleanupRecord {
                canonical_data_root: root.path().to_owned(),
                tombstone_name: format!("{PREFIX}{}", Uuid::new_v4()),
                marker_nonce: Uuid::new_v4(),
            };
            instance.target(Path::new(MARKER), false)?.replace(|f| {
                f.write_all(record.marker_nonce.to_string().as_bytes())?;
                Ok(())
            })?;
            let db = core.db()?;
            let _queue_guard = QUEUE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let mut records = load_queue(db)?;
            records.push(record);
            save_queue(db, &records)?;
            let record = records.last().expect("just appended tombstone");
            db.consume_once(&trust_key(paths, &id))?;
            instance.verify()?;
            drop(instance);
            instances.publish_child(&id, &record.tombstone_name)?;
            let taken = instances.child(&record.tombstone_name, false)?;
            if let Err(err) = identity.verify_at(&taken) {
                drop(taken);
                instances.publish_child(&record.tombstone_name, &id)?;
                return Err(err);
            }
            drop(taken);
            drop(identity);
            record.remove(&root, &instances)?;
            records.pop();
            save_queue(db, &records)
        })
        .await
        .map_err(|e| DmcError::internal(format!("Import cleanup task failed: {e}")))?
    }

    pub(in crate::app) fn sweep_pending_instance_cleanups(&self) {
        let _guard = QUEUE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let Ok(p) = self.persistent() else { return };
        let Ok(mut records) = load_queue(&p.db) else {
            return;
        };
        if records.is_empty() {
            return;
        }
        let Ok(root) = BoundDir::open_trusted_root(&p.paths.data_root) else {
            return;
        };
        let Ok(instances) = root.child("instances", false) else {
            return;
        };
        let old_len = records.len();
        records.retain(|rec| rec.remove(&root, &instances).is_err());
        if records.len() != old_len {
            let _ = save_queue(&p.db, &records);
        }
    }
}
