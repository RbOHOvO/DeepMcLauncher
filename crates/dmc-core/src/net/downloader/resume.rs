//! Validate partial responses and retire stale checkpoints before allowing a clean retry.

use super::staging::StagedDownload;
use super::verify::{checkpoint_matches_digest, verify_staged_file};
use super::DownloadPlan;
use crate::error::DmcResult;
use tokio::fs::File;

#[derive(Debug, Eq, PartialEq)]
pub(super) enum RangeRecovery {
    Verified,
    Restart,
}

pub(super) async fn recover_after_416(
    item: &DownloadPlan,
    staged: &File,
    checkpoint_len: u64,
) -> DmcResult<RangeRecovery> {
    if checkpoint_matches_digest(item, staged, checkpoint_len).await {
        return Ok(RangeRecovery::Verified);
    }
    // 下一次请求从这个句柄的实际长度计算 Range；清空后自然发送完整 GET。
    staged.set_len(0).await?;
    Ok(RangeRecovery::Restart)
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum BodyDecision {
    Publish,
    Restart,
    Fail,
}

/// Verification, invalidation and retry authorization run while the caller owns the destination lock.
pub(super) async fn verify_body(
    plan: &DownloadPlan,
    staged: &mut StagedDownload,
    length: u64,
    hash: Option<&str>,
    resumed: bool,
    already_retried: bool,
) -> DmcResult<BodyDecision> {
    if verify_staged_file(plan, &staged.file, length, hash).await? {
        return Ok(BodyDecision::Publish);
    }
    // Invalidate the named checkpoint first: even dropping the future during truncation is safe.
    staged.invalidate_checkpoint()?;
    staged.file.set_len(0).await?;
    Ok(if resumed && !already_retried {
        BodyDecision::Restart
    } else {
        BodyDecision::Fail
    })
}

#[cfg(test)]
#[path = "resume_tests.rs"]
mod tests;
