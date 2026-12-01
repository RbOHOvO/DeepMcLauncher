//! Dispatch the offline preflight command through the same typed API as desktop callers.

use serde_json::Value;

use super::Invocation;
use crate::content::preflight::PreflightRequest;
use crate::DmcResult;

pub(super) async fn preflight(ctx: Invocation<'_>, req: PreflightRequest) -> DmcResult<Value> {
    let report = ctx.core().preflight(req, ctx.cancel.clone()).await?;
    Ok(serde_json::to_value(report)?)
}
