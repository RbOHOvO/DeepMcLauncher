//! 核心应用的实例条件回滚入口。

use std::path::Path;

use super::AppCore;
use crate::storage::GuardedRollbackOutcome;
use crate::DmcResult;

impl AppCore {
    /// 由快照管理器持实例写锁回滚，并按调用方选择处理缺失文件。
    pub async fn rollback_instance_snapshot(
        &self,
        instance_id: &str,
        snapshot_id: &str,
        skip_missing: bool,
    ) -> DmcResult<()> {
        self.rollback_instance_snapshot_checked(instance_id, snapshot_id, skip_missing, None)
            .await
    }

    /// Restore a formal instance only while its revision still matches the caller's receipt.
    pub async fn rollback_instance_snapshot_checked(
        &self,
        instance_id: &str,
        snapshot_id: &str,
        skip_missing: bool,
        expected_rev: Option<u64>,
    ) -> DmcResult<()> {
        self.snapshot_manager()
            .rollback_snapshot_checked(
                &self.m2_root(instance_id)?,
                instance_id,
                snapshot_id,
                &self.trash_store()?,
                skip_missing,
                expected_rev,
            )
            .await
    }

    /// Restore a snapshot and report skipped paths while honoring request cancellation.
    pub async fn rollback_instance_snapshot_cancellable(
        &self,
        instance_id: &str,
        snapshot_id: &str,
        skip_missing: bool,
        expected_rev: Option<u64>,
        cancel: tokio_util::sync::CancellationToken,
    ) -> DmcResult<Vec<String>> {
        self.snapshot_manager()
            .rollback_cancellable(
                &self.m2_root(instance_id)?,
                instance_id,
                snapshot_id,
                &self.trash_store()?,
                skip_missing,
                expected_rev,
                cancel,
            )
            .await
    }

    /// 持正式实例写锁复核调用方条件并回滚快照。
    pub async fn rollback_instance_snapshot_guarded(
        &self,
        instance_id: &str,
        snapshot_id: &str,
        skip_missing: bool,
        verify_under_lock: impl Fn(&Path) -> DmcResult<bool> + Send + 'static,
    ) -> DmcResult<GuardedRollbackOutcome> {
        self.snapshot_manager()
            .rollback_snapshot_guarded(
                &self.m2_root(instance_id)?,
                instance_id,
                snapshot_id,
                &self.trash_store()?,
                skip_missing,
                verify_under_lock,
            )
            .await
    }
}
