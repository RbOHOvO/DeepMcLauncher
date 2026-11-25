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
        self.rollback_instance_snapshot_guarded(instance_id, snapshot_id, skip_missing, |_| {
            Ok(true)
        })
        .await
        .map(|_| ())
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
