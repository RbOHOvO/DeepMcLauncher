//! Authoritative instance metadata. All public mutations take the same lock as launch/recovery.
use std::{
    fs,
    io::{Cursor, Read},
    rc::Rc,
    sync::Arc,
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::{locks::validate_id, paths::MetadataDir, AppDb, FsPaths, InstanceLockManager};
use crate::error::{DmcError, DmcResult, ErrorCode};
use crate::types::InstanceConfig;

const CONFIG: &str = "instance.toml";
const PENDING: &str = "pending_op.json";
const ARCHIVE: &str = "configs.tar.zst";
const KIND: &str = "save_instance_config";

#[derive(Debug, Clone)]
pub struct InstanceStore {
    paths: FsPaths,
    db: Arc<AppDb>,
}

impl InstanceStore {
    /// Initialize the data layout. The caller holds the app-wide writer lock for its session.
    pub fn new(paths: FsPaths, db: Arc<AppDb>) -> DmcResult<Self> {
        paths.ensure_data_dirs()?;
        Ok(Self { paths, db })
    }

    fn base(&self) -> DmcResult<Rc<MetadataDir>> {
        let data = Rc::new(MetadataDir::open(&self.paths.data_root)?);
        Ok(Rc::new(data.child("instances")?))
    }

    fn dir(&self, id: &str) -> DmcResult<Rc<MetadataDir>> {
        validate_id(id)?;
        Ok(Rc::new(self.base()?.child(id)?))
    }

    pub fn load_instance(&self, id: &str) -> DmcResult<InstanceConfig> {
        decode(&self.dir(id)?.read(CONFIG)?, id)
    }

    pub fn list_instances(&self) -> DmcResult<Vec<InstanceConfig>> {
        let base = self.base()?;
        let mut instances = Vec::new();
        for entry in fs::read_dir(self.paths.instances_dir())? {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let id = entry.file_name();
            let Some(id) = id.to_str() else { continue };
            // Ignore unpublished staging directories and unrelated folders.
            if id.starts_with('.') {
                continue;
            }
            let dir = base.child(id)?;
            match dir.read(CONFIG) {
                Ok(bytes) => {
                    validate_id(id)?;
                    instances.push(decode(&bytes, id)?);
                }
                Err(e) if e.code == ErrorCode::NotFound => {}
                Err(e) => return Err(e),
            }
        }
        instances.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(instances)
    }

    pub async fn create_instance(&self, config: &InstanceConfig) -> DmcResult<()> {
        let _guard = InstanceLockManager
            .acquire_for_write(&config.id, &self.db)
            .await?;
        if config.mutation_rev != 0 {
            return Err(DmcError::invalid_params(
                "A new instance must start at revision zero",
            ));
        }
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
        // A crash before publication leaves only a private staging name; the ID remains reusable.
        let result = result.and_then(|()| base.publish(&staging, &config.id));
        if result.is_err() {
            let _ = fs::remove_dir_all(self.paths.instances_dir().join(&staging));
        }
        result
    }

    /// Reject stale caller revisions, capture the previous on-disk document and increment once.
    /// The caller's revision advances only after the transaction completes.
    pub async fn save_instance_atomic(&self, config: &mut InstanceConfig) -> DmcResult<()> {
        let _guard = InstanceLockManager
            .acquire_for_write(&config.id, &self.db)
            .await?;
        let instance = self.dir(&config.id)?;
        let meta = instance.ensure_child(".dmc")?;
        require_idle(&meta)?;
        let old = instance.read(CONFIG)?;
        let current = decode(&old, &config.id)?;
        if config.mutation_rev != current.mutation_rev {
            return Err(DmcError::new(
                ErrorCode::CloneBaseConflict,
                "Instance revision has changed",
            ));
        }
        let mut next = config.clone();
        next.mutation_rev = current
            .mutation_rev
            .checked_add(1)
            .ok_or_else(|| DmcError::internal("Instance revision overflow"))?;
        let new = toml::to_string_pretty(&next)?;
        let pending = snapshot(&meta, current.mutation_rev, &old, new.as_bytes())?;
        meta.replace(PENDING, &serde_json::to_vec(&pending)?)?;
        instance.replace(CONFIG, new.as_bytes())?;
        meta.unlink(PENDING)?;
        config.mutation_rev = next.mutation_rev;
        Ok(())
    }

    /// Recover an interrupted metadata save under the write lock. Other operation journals
    /// belong to their respective recovery services and continue to block writes.
    pub async fn recover_instance_config(&self, id: &str) -> DmcResult<bool> {
        let _guard = InstanceLockManager.acquire_for_write(id, &self.db).await?;
        let instance = self.dir(id)?;
        let meta = instance.ensure_child(".dmc")?;
        let Some(bytes) = optional_read(&meta, PENDING)? else {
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
        let backup = read_backup(&snap).map_err(|_| {
            DmcError::rollback_missing_files("Instance metadata backup unavailable")
        })?;
        if fingerprint(&backup) != item.old_sha256 {
            return Err(DmcError::rollback_missing_files(
                "Instance metadata backup fingerprint mismatch",
            ));
        }
        decode(&backup, id)?;
        let current = fingerprint(&instance.read(CONFIG)?);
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
        let _guard = InstanceLockManager.acquire_for_write(id, &self.db).await?;
        let base = self.base()?;
        {
            let dir = Rc::new(base.child(id)?);
            decode(&dir.read(CONFIG)?, id)?;
            require_idle(dir.ensure_child(".dmc")?.as_ref())?;
        }
        // Unpublish before recursive removal; a failed cleanup cannot expose a partial instance.
        let tomb = format!(".deleting-{}", Uuid::new_v4());
        base.rename(id, &tomb)?;
        fs::remove_dir_all(self.paths.instances_dir().join(tomb))?;
        super::paths::sync_dir(&self.paths.instances_dir())
    }
}

fn decode(bytes: &[u8], id: &str) -> DmcResult<InstanceConfig> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| DmcError::invalid_params("Non-UTF8 instance.toml"))?;
    let config: InstanceConfig =
        toml::from_str(text).map_err(|_| DmcError::invalid_params("Invalid instance.toml"))?;
    if config.id != id {
        return Err(DmcError::invalid_params(
            "Instance id differs from its directory name",
        ));
    }
    Ok(config)
}

fn optional_read(dir: &MetadataDir, name: &str) -> DmcResult<Option<Vec<u8>>> {
    match dir.read(name) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.code == ErrorCode::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn require_idle(meta: &MetadataDir) -> DmcResult<()> {
    if optional_read(meta, PENDING)?.is_some() {
        return Err(DmcError::instance_busy(
            "Instance has an unfinished operation",
        ));
    }
    Ok(())
}

#[derive(Serialize, Deserialize)]
struct Journal {
    pre_snapshot_id: String,
    op_kind: String,
    items: Vec<JournalItem>,
}

#[derive(Serialize, Deserialize)]
struct JournalItem {
    rel_path: String,
    existed_before: bool,
    old_backup_ref: String,
    old_sha256: String,
    expected_new_sha256: String,
}

fn fingerprint(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn snapshot(meta: &Rc<MetadataDir>, rev: u64, old: &[u8], new: &[u8]) -> DmcResult<Journal> {
    let snaps = meta.ensure_child("snapshots")?;
    let id = Uuid::new_v4().to_string();
    snaps.mkdir(&id)?;
    let snap = snaps.child(&id)?;
    let encoder = zstd::Encoder::new(Vec::new(), 1)?;
    let mut tar = tar::Builder::new(encoder);
    let mut header = tar::Header::new_gnu();
    header.set_mode(0o600);
    header.set_size(old.len() as u64);
    tar.append_data(&mut header, CONFIG, old)?;
    snap.replace(ARCHIVE, &tar.into_inner()?.finish()?)?;
    let item = JournalItem {
        rel_path: CONFIG.to_owned(),
        existed_before: true,
        old_backup_ref: ARCHIVE.to_owned(),
        old_sha256: fingerprint(old),
        expected_new_sha256: fingerprint(new),
    };
    snap.replace(
        "manifest.json",
        &serde_json::to_vec(&serde_json::json!({
            "op_kind": KIND, "base_rev": rev, "items": [&item]
        }))?,
    )?;
    Ok(Journal {
        pre_snapshot_id: id,
        op_kind: KIND.to_owned(),
        items: vec![item],
    })
}

fn read_backup(snap: &MetadataDir) -> DmcResult<Vec<u8>> {
    let bytes = snap.read(ARCHIVE)?;
    let mut archive = tar::Archive::new(zstd::Decoder::new(Cursor::new(bytes))?);
    let mut entries = archive.entries()?;
    let mut entry = entries
        .next()
        .transpose()?
        .ok_or_else(|| DmcError::rollback_missing_files("Empty backup"))?;
    if !entry.header().entry_type().is_file()
        || entry.path()?.as_ref() != std::path::Path::new(CONFIG)
    {
        return Err(DmcError::rollback_missing_files(
            "Unexpected metadata backup",
        ));
    }
    let mut old = Vec::new();
    entry.read_to_end(&mut old)?;
    Ok(old)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{GameSpec, LoaderKind};

    fn setup() -> (tempfile::TempDir, InstanceStore, InstanceConfig) {
        let temp = tempfile::tempdir().unwrap();
        let p = FsPaths::from_roots(temp.path().join("app"), temp.path().join("data"));
        p.ensure_app_dirs().unwrap();
        let db = Arc::new(AppDb::open(p.db_path()).unwrap());
        let store = InstanceStore::new(p, db).unwrap();
        let config = InstanceConfig::new(
            "inst_A",
            "Plant",
            "now",
            GameSpec {
                mc_version: "1.21.1".into(),
                loader: LoaderKind::Vanilla,
                loader_version: String::new(),
            },
        );
        (temp, store, config)
    }

    #[tokio::test]
    async fn lifecycle_handles_imports_and_stale_edits() {
        let (_temp, store, mut cfg) = setup();
        store.create_instance(&cfg).await.unwrap();
        assert!(store.create_instance(&cfg).await.is_err());
        let instances = store.paths.instances_dir();
        fs::create_dir(instances.join("orphan")).unwrap();
        let mut imported = cfg.clone();
        imported.id = "inst_B".into();
        fs::create_dir(instances.join(&imported.id)).unwrap();
        fs::write(
            instances.join(&imported.id).join(CONFIG),
            toml::to_string(&imported).unwrap(),
        )
        .unwrap();
        assert_eq!(
            store.list_instances().unwrap(),
            [cfg.clone(), imported.clone()]
        );
        store.save_instance_atomic(&mut imported).await.unwrap();
        let mut stale = cfg.clone();
        cfg.name = "Updated name".into();
        store.save_instance_atomic(&mut cfg).await.unwrap();
        assert_eq!(cfg.mutation_rev, 1);
        assert_eq!(store.load_instance(&cfg.id).unwrap(), cfg);
        assert_eq!(
            store
                .save_instance_atomic(&mut stale)
                .await
                .unwrap_err()
                .code,
            ErrorCode::CloneBaseConflict
        );
        assert_eq!(stale.mutation_rev, 0);
        store.db.insert_run_starting("run", &cfg.id, None).unwrap();
        assert_eq!(
            store.save_instance_atomic(&mut cfg).await.unwrap_err().code,
            ErrorCode::InstanceBusy
        );
        assert_eq!(
            store.delete_instance_dir(&cfg.id).await.unwrap_err().code,
            ErrorCode::InstanceBusy
        );
        store.db.mark_run_exited("run").unwrap();
        store.delete_instance_dir(&cfg.id).await.unwrap();
        assert_eq!(store.list_instances().unwrap(), [imported]);
        assert!(instances.join("orphan").is_dir());
    }

    #[tokio::test]
    async fn recovery_preserves_unknown_content_and_verifies_backup_before_rollback() {
        let (_temp, store, mut cfg) = setup();
        store.create_instance(&cfg).await.unwrap();
        let instance = store.dir(&cfg.id).unwrap();
        let meta = instance.ensure_child(".dmc").unwrap();
        let old = instance.read(CONFIG).unwrap();
        cfg.name = "Changed".into();
        cfg.mutation_rev += 1;
        let new = toml::to_string(&cfg).unwrap();
        let journal = snapshot(&meta, 0, &old, new.as_bytes()).unwrap();
        meta.replace(PENDING, &serde_json::to_vec(&journal).unwrap())
            .unwrap();
        assert_eq!(
            store.save_instance_atomic(&mut cfg).await.unwrap_err().code,
            ErrorCode::InstanceBusy
        );
        instance.replace(CONFIG, b"player edit").unwrap();
        assert_eq!(
            store
                .recover_instance_config(&cfg.id)
                .await
                .unwrap_err()
                .code,
            ErrorCode::InstanceBusy
        );
        assert_eq!(instance.read(CONFIG).unwrap(), b"player edit");
        instance.replace(CONFIG, new.as_bytes()).unwrap();
        let snapshots = Rc::new(meta.child("snapshots").unwrap());
        let snap = snapshots.child(&journal.pre_snapshot_id).unwrap();
        let archive = snap.read(ARCHIVE).unwrap();
        snap.replace(ARCHIVE, b"damaged").unwrap();
        assert_eq!(
            store
                .recover_instance_config(&cfg.id)
                .await
                .unwrap_err()
                .code,
            ErrorCode::RollbackMissingFiles
        );
        assert_eq!(instance.read(CONFIG).unwrap(), new.as_bytes());
        snap.replace(ARCHIVE, &archive).unwrap();
        assert!(store.recover_instance_config(&cfg.id).await.unwrap());
        assert_eq!(instance.read(CONFIG).unwrap(), old);
        assert!(!store.recover_instance_config(&cfg.id).await.unwrap());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn instance_and_metadata_links_cannot_redirect_edits() {
        let (temp, store, mut cfg) = setup();
        store.create_instance(&cfg).await.unwrap();
        let dir = store.paths.instances_dir().join(&cfg.id);
        let outside = temp.path().join("external");
        fs::create_dir(&outside).unwrap();
        fs::rename(dir.join(".dmc"), dir.join(".original")).unwrap();
        std::os::unix::fs::symlink(&outside, dir.join(".dmc")).unwrap();
        assert!(store.save_instance_atomic(&mut cfg).await.is_err());
        assert!(store.delete_instance_dir(&cfg.id).await.is_err());
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
        let alias = store.paths.instances_dir().join("alias");
        std::os::unix::fs::symlink(&dir, alias).unwrap();
        assert!(store.delete_instance_dir("alias").await.is_err());
        assert!(dir.is_dir());
    }
}
