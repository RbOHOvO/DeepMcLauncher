//! BBSMC contributes a stable leading window so legacy offsets still address the combined list.

use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use super::{
    rank_bbsmc, search_bbsmc_page, AppDb, ContentSearchHit, ContentSearchRequest, DmcError,
    DmcResult, ModrinthClient,
};
use crate::app::meta_cache::MetaCache;

const PREFIX_LIMIT: usize = 8;

#[derive(Default, Serialize, Deserialize)]
pub(super) struct CommunityPrefix {
    pub(super) hits: Vec<ContentSearchHit>,
    pub(super) total: usize,
}

impl CommunityPrefix {
    pub(super) fn window(&self, offset: usize, limit: usize) -> (Vec<ContentSearchHit>, usize) {
        let hits = self.hits.iter().skip(offset).take(limit).cloned().collect();
        (hits, offset.saturating_sub(self.hits.len()))
    }
}

pub(super) async fn load(
    db: &AppDb,
    client: &ModrinthClient,
    req: &ContentSearchRequest,
    cancel: &CancellationToken,
) -> DmcResult<CommunityPrefix> {
    let lookup = ContentSearchRequest {
        offset: 0,
        limit: PREFIX_LIMIT,
        ..req.clone()
    };
    let key = MetaCache::hash_key(
        "bbsmc_prefix:",
        &serde_json::to_string(&(client.endpoint(&["search"])?.as_str(), &lookup))?,
    );
    let cache = db.clone();
    let read_key = key.clone();
    let cached = tokio::task::spawn_blocking(move || cache.get(&read_key))
        .await
        .map_err(|err| DmcError::internal(format!("BBSMC cache lookup failed: {err}")))??;
    if let Some(prefix) = cached
        .as_deref()
        .and_then(|json| serde_json::from_str(json).ok())
    {
        return Ok(prefix);
    }
    let (hits, total, _) = match search_bbsmc_page(client, &lookup, cancel.clone()).await {
        Ok(page) => page,
        Err(err) if cancel.is_cancelled() => return Err(err),
        Err(_) => (Vec::new(), 0, true),
    };
    let mut hits = rank_bbsmc(hits, &lookup.query);
    hits.truncate(PREFIX_LIMIT);
    let prefix = CommunityPrefix { hits, total };
    // Keep the prefix longer than the 5-minute aggregate page cache, including an empty prefix.
    let value = serde_json::to_string(&prefix)?;
    let cache = db.clone();
    tokio::task::spawn_blocking(move || cache.set_with_ttl(&key, &value, Some(900)))
        .await
        .map_err(|err| DmcError::internal(format!("BBSMC cache write failed: {err}")))??;
    Ok(prefix)
}
