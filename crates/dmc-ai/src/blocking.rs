//! 限制工作台磁盘任务并发，并把文件和数据库操作移出异步执行线程。

use dmc_core::{DmcError, DmcResult};
use tokio::sync::Semaphore;

static IO_SLOTS: Semaphore = Semaphore::const_new(4);

/// 在阻塞池中执行磁盘操作，任务结账前始终占用一个并发名额。
pub(crate) async fn run<T: Send + 'static>(
    operation: impl FnOnce() -> DmcResult<T> + Send + 'static,
) -> DmcResult<T> {
    let permit = IO_SLOTS
        .acquire()
        .await
        .map_err(|_| DmcError::internal("工作台 I/O 信号量已关闭"))?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        operation()
    })
    .await
    .map_err(|_| DmcError::internal("工作台磁盘任务异常结束"))?
}
