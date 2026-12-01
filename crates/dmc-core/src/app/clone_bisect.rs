//! Public clone-only campaign operations on the clone lock and blocking I/O pool.

use super::{m2_content::m2_blocking, AppCore};
use crate::mc::clones::{
    self,
    bisect::{
        self, BisectRecordRequest, BisectResetRequest, BisectStartRequest, BisectView,
        VerifiedPlayerObservation,
    },
};
use crate::{storage::AppDb, DmcResult, ErrorCode};
use std::{path::Path, sync::Arc};

impl AppCore {
    /// Begin bisection from a tracked reproducing baseline on the same clone.
    pub async fn bisect_start(&self, request: BisectStartRequest) -> DmcResult<BisectView> {
        let clone_id = request.clone_id.clone();
        self.with_bisect_lock(&clone_id, true, move |data, db| {
            bisect::start(data, db, request)
        })
        .await
    }

    /// Consume a tracked trial once, optionally binding a verified player choice.
    pub async fn bisect_record(
        &self,
        request: BisectRecordRequest,
        player: Option<VerifiedPlayerObservation>,
    ) -> DmcResult<BisectView> {
        let clone_id = request.clone_id.clone();
        let replay = request.clone();
        let result = self
            .with_bisect_lock(&clone_id, true, move |data, db| {
                bisect::record(data, db, request, player)
            })
            .await;
        match result {
            Err(busy) if busy.code == ErrorCode::InstanceBusy => {
                self.with_bisect_lock(&clone_id, false, move |data, _| {
                    bisect::replay_receipt(data, &replay)?.ok_or(busy)
                })
                .await
            }
            other => other,
        }
    }

    /// Read the last committed trial or interrupted transaction without recovery.
    pub async fn bisect_status(&self, clone_id: &str) -> DmcResult<BisectView> {
        let id = clone_id.to_owned();
        self.with_bisect_lock(clone_id, false, move |data, _| bisect::status(data, &id))
            .await
    }

    /// Restore original names, clear campaign state and invalidate trial verification.
    pub async fn bisect_reset(&self, request: BisectResetRequest) -> DmcResult<BisectView> {
        let clone_id = request.clone_id.clone();
        self.with_bisect_lock(&clone_id, true, move |data, _| bisect::reset(data, request))
            .await
    }

    async fn with_bisect_lock(
        &self,
        clone_id: &str,
        write: bool,
        run: impl FnOnce(&Path, &AppDb) -> DmcResult<BisectView> + Send + 'static,
    ) -> DmcResult<BisectView> {
        clones::validate_clone_id(clone_id)?;
        let p = Arc::clone(self.persistent()?);
        let guard = if write {
            self.instance_locks
                .acquire_for_clone(clone_id, &p.db)
                .await?
        } else {
            self.instance_locks.acquire_clone_mutex(clone_id).await?
        };
        m2_blocking(move || {
            let _guard = guard;
            run(&p.paths.data_root, &p.db)
        })
        .await
    }
}
