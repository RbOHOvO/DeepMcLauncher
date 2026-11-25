//! Minecraft 清单与加载器请求共用的镜像选择及热切换。

use std::{collections::BTreeSet, future::Future};

use tokio_util::sync::CancellationToken;

use crate::net::mirrors::{ActiveMirrorSnapshot, MirrorRegistry};
use crate::{DmcError, DmcResult, ErrorCode};

fn no_mirrors() -> DmcError {
    DmcError::paused_no_mirror("所有下载源均已关闭，请至少开启一个下载源。")
}

/// 检查当前是否有已启用的下载源。
pub(in crate::commands) fn ensure_mc_mirror(mirrors: &MirrorRegistry) -> DmcResult<()> {
    if mirrors.has_any_active_mirror() {
        Ok(())
    } else {
        Err(no_mirrors())
    }
}

/// 按当前优先级尝试支持请求的镜像，任一源热关闭时立即推进至下一源。
pub(super) async fn with_mc_mirror<T, F>(
    mirrors: &MirrorRegistry,
    cancel: &CancellationToken,
    mut request: impl FnMut(ActiveMirrorSnapshot) -> Option<F>,
) -> DmcResult<T>
where
    F: Future<Output = DmcResult<T>>,
{
    let mut last_error = None;
    let mut attempted = BTreeSet::new();
    while let Some(mirror) = mirrors
        .active_snapshots()
        .into_iter()
        .find(|snapshot| attempted.insert(snapshot.mirror.id()))
    {
        let mirror_cancel = mirror.cancel_token.clone();
        let Some(attempt) = request(mirror) else {
            continue;
        };
        let result = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(crate::commands::cancelled()),
            () = mirror_cancel.cancelled() => continue,
            result = attempt => result,
        };
        match result {
            Ok(value) => return Ok(value),
            Err(error) if error.code == ErrorCode::Cancelled => return Err(error),
            Err(error) => last_error = Some(error),
        }
    }
    crate::commands::check_cancel(cancel)?;
    ensure_mc_mirror(mirrors)?;
    Err(last_error.unwrap_or_else(|| DmcError::network("当前下载源均不支持该请求。")))
}

#[cfg(test)]
#[path = "mirror_select_tests.rs"]
mod tests;
