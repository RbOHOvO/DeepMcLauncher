//! Associate SQLite run records with the physical DataRoot holding their shared leases.

use rusqlite::{params, Connection, OptionalExtension};

use super::{read_run, AppDb, RUN_BY_ID};
use crate::storage::{run_leases::RunLeases, FsPaths};
use crate::{DmcResult, RunState};

fn root_key(run_id: &str) -> String {
    format!("storage:run_root:{run_id}")
}

impl AppDb {
    pub(crate) fn open_for_paths(paths: &FsPaths) -> DmcResult<Self> {
        paths.ensure_data_dirs()?;
        let mut db = Self::open(paths.db_path())?;
        let leases = RunLeases::new(paths, &db)?;
        leases.clean_owner_orphans(&db)?;
        for run in db.list_non_exited_runs()? {
            let key = root_key(&run.run_id);
            if db.get(&key)?.is_some_and(|id| id != leases.root_id) {
                continue;
            }
            let _guard = leases.lock(&run.instance_id)?;
            db.set_with_ttl(&key, &leases.root_id, None)?;
            leases.create(&run, true)?;
        }
        db.leases = Some(leases);
        db = db.with_trash_root(&paths.data_root);
        db.trash_scope()?;
        Ok(db)
    }

    pub(crate) fn require_shared_idle(
        &self,
        instance: &str,
        include_clones: bool,
    ) -> DmcResult<()> {
        match &self.leases {
            Some(leases) => leases.require_idle(instance, include_clones),
            None => Ok(()),
        }
    }

    pub(super) fn sync_run_lease(
        &self,
        conn: &Connection,
        run_id: &str,
        create: bool,
    ) -> DmcResult<()> {
        let Some(leases) = &self.leases else {
            return Ok(());
        };
        let run = conn.query_row(RUN_BY_ID, [run_id], read_run)?;
        let key = root_key(run_id);
        if create {
            // Called inside the STARTING transaction, before allowing the JVM spawn.
            conn.execute(
                "INSERT INTO cache_kv(key, value) VALUES (?1, ?2)",
                params![key, leases.root_id],
            )?;
            return leases.create(&run, false);
        }
        let root: Option<String> = conn
            .query_row("SELECT value FROM cache_kv WHERE key = ?1", [&key], |row| {
                row.get(0)
            })
            .optional()?;
        if root.as_deref() == Some(leases.root_id.as_str()) {
            leases.update(&run)?;
        }
        if run.state == RunState::Exited {
            conn.execute("DELETE FROM cache_kv WHERE key = ?1", [&key])?;
        }
        Ok(())
    }
}
