//! DataRoot-scoped instance locks and durable JVM identities shared across AppDirs.

use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};

use fs2::FileExt;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::dir_handle::BoundDir;
use super::{validate_id, AppDb, FsPaths};
use crate::mc::launcher::process_identity::{observe_process, ProcessIdentity};
use crate::{ActiveRunRecord, DmcError, DmcResult, ErrorCode, RunState};

#[derive(Debug, Clone)]
pub(super) struct RunLeases {
    root: PathBuf,
    app_id: String,
    pub(super) root_id: String,
}

#[derive(Serialize, Deserialize)]
struct Lease {
    app_id: String,
    clone_id: Option<String>,
    pid: Option<u32>,
    proc_start_time_ns: Option<i64>,
}

impl RunLeases {
    pub(super) fn new(paths: &FsPaths, db: &AppDb) -> DmcResult<Self> {
        let app_id = match db.get("storage:run_lease_owner")? {
            Some(id) => id,
            None => {
                let id = Uuid::new_v4().to_string();
                db.set_with_ttl("storage:run_lease_owner", &id, None)?;
                id
            }
        };
        let root = BoundDir::open_trusted_root(&paths.data_root)?;
        let (volume, directory) = root.metadata_dir().identity()?;
        Ok(Self {
            root: root.path().to_path_buf(),
            root_id: format!("{volume}:{directory}"),
            app_id,
        })
    }

    fn dir(&self, group: &str) -> DmcResult<BoundDir> {
        BoundDir::open_trusted_root(&self.root)?
            .child(".dmc-locks", true)?
            .child(group, true)
    }

    /// Contended OS locks return INSTANCE_BUSY. Never unlink the lock inode.
    pub(super) fn lock(&self, instance: &str) -> DmcResult<File> {
        validate_id(instance)?;
        let dir = self.dir("instances")?;
        let name = format!("{}.lock", instance.to_ascii_lowercase());
        let target = dir.file(Path::new(&name))?;
        let file = match target.open()? {
            Some((file, _)) => file,
            None => match target.create_new() {
                Ok(file) => file,
                Err(err) => target.open()?.map(|(f, _)| f).ok_or(err)?,
            },
        };
        FileExt::try_lock_exclusive(&file).map_err(|error| {
            if error.kind() == std::io::ErrorKind::WouldBlock
                || error.raw_os_error() == fs2::lock_contended_error().raw_os_error()
            {
                DmcError::instance_busy("Another launcher is using this instance")
            } else {
                error.into()
            }
        })?;
        Ok(file)
    }

    fn instance_runs(&self, instance: &str) -> DmcResult<BoundDir> {
        validate_id(instance)?;
        self.dir("runs")?
            .child(&instance.to_ascii_lowercase(), true)
    }

    pub(super) fn create(&self, run: &ActiveRunRecord, migrate: bool) -> DmcResult<()> {
        validate_id(&run.run_id)?;
        let dir = self.instance_runs(&run.instance_id)?;
        let name = format!("{}.lease", run.run_id);
        if migrate && dir.metadata_dir().has_file(&name)? {
            let lease: Lease =
                serde_json::from_slice(&dir.metadata_dir().read_bounded(&name, 8192)?)?;
            if lease.app_id != self.app_id {
                return Err(DmcError::conflict("Run lease belongs to another launcher"));
            }
            return self.update(run);
        }
        let tmp = format!(".{}.tmp", Uuid::new_v4());
        let staged = dir.target(Path::new(&tmp), false)?;
        staged.replace(|f| Ok(f.write_all(&self.bytes(run)?)?))?;
        let result = dir.publish_child(&tmp, &name);
        if result.is_err() {
            let _ = staged.unlink();
        }
        result
    }

    fn bytes(&self, run: &ActiveRunRecord) -> DmcResult<Vec<u8>> {
        Ok(serde_json::to_vec(&Lease {
            app_id: self.app_id.clone(),
            clone_id: run.clone_id.clone(),
            pid: run.pid,
            proc_start_time_ns: run.proc_start_time_ns,
        })?)
    }

    pub(super) fn update(&self, run: &ActiveRunRecord) -> DmcResult<()> {
        validate_id(&run.run_id)?;
        let dir = self.instance_runs(&run.instance_id)?;
        let name = format!("{}.lease", run.run_id);
        let lease: Lease = match dir.metadata_dir().read_bounded(&name, 8192) {
            Ok(bytes) => serde_json::from_slice(&bytes)?,
            Err(err) if err.code == ErrorCode::NotFound && run.state == RunState::Exited => {
                return Ok(())
            }
            Err(err) => return Err(err),
        };
        if lease.app_id != self.app_id {
            return Err(DmcError::conflict("Run lease belongs to another launcher"));
        }
        if run.state == RunState::Exited {
            return unlink_if_present(&dir, &name);
        }
        dir.write_file(&name, &self.bytes(run)?)
    }

    /// The AppDir writer lock is held and its supervisor has not started. Only this
    /// owner can prove an unknown STARTING lease never made it to the spawn boundary.
    pub(super) fn clean_owner_orphans(&self, db: &AppDb) -> DmcResult<()> {
        let runs = self.dir("runs")?;
        for instance in runs.metadata_dir().names()? {
            validate_id(&instance)?;
            let dir = runs.child(&instance, false)?;
            for name in dir.metadata_dir().names()? {
                let Some(id) = name.strip_suffix(".lease") else {
                    continue;
                };
                let stale = || -> DmcResult<bool> {
                    let raw = match dir.metadata_dir().read_bounded(&name, 8192) {
                        Err(e) if e.code == ErrorCode::NotFound => return Ok(false),
                        other => other?,
                    };
                    let lease: Lease = serde_json::from_slice(&raw)?;
                    Ok(lease.app_id == self.app_id
                        && db.get_run(id)?.is_none_or(|r| r.state == RunState::Exited))
                };
                if stale()? {
                    let _lock = self.lock(&instance)?;
                    if stale()? {
                        unlink_if_present(&dir, &name)?;
                    }
                }
            }
        }
        Ok(())
    }

    pub(super) fn require_idle(&self, instance: &str, include_clones: bool) -> DmcResult<()> {
        let dir = self.instance_runs(instance)?;
        for name in dir.metadata_dir().names()? {
            if !name.ends_with(".lease") {
                continue;
            }
            let bytes = match dir.metadata_dir().read_bounded(&name, 8192) {
                Ok(bytes) => bytes,
                Err(error) if error.code == ErrorCode::NotFound => continue,
                Err(error) => return Err(error),
            };
            let lease: Lease = serde_json::from_slice(&bytes)?;
            if !include_clones && lease.clone_id.is_some() {
                continue;
            }
            let ended = match (lease.pid.map(observe_process), lease.proc_start_time_ns) {
                (Some(ProcessIdentity::Gone), _) => true,
                (Some(ProcessIdentity::Started(now)), Some(birth)) if birth > 0 => {
                    !ProcessIdentity::matches_start(now, birth)
                        && !ProcessIdentity::ambiguous_start(now, birth)
                }
                _ => false,
            };
            if ended {
                unlink_if_present(&dir, &name)?;
            } else {
                return Err(DmcError::instance_busy(
                    "A launcher has an active or unverified game process for this instance",
                ));
            }
        }
        Ok(())
    }
}

fn unlink_if_present(dir: &BoundDir, name: &str) -> DmcResult<()> {
    match dir.metadata_dir().unlink(name) {
        Err(err) if err.code == ErrorCode::NotFound => Ok(()),
        result => result,
    }
}
