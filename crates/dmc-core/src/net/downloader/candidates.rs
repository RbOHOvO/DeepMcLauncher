//! Route manifest URLs in order, binding each connection to the owning provider's enablement token.

use std::collections::HashSet;

use crate::net::mirrors::{ActiveMirrorSnapshot, MirrorRegistry};
use crate::types::DownloadItem;

pub(crate) struct DownloadPlan {
    pub(crate) item: DownloadItem,
    pub(crate) fallback_urls: Vec<String>,
    /// Additional digest supplied by a pack manifest, including SHA-512-only entries.
    pub(crate) sha512: Option<String>,
}

impl From<DownloadItem> for DownloadPlan {
    fn from(item: DownloadItem) -> Self {
        Self {
            item,
            fallback_urls: Vec::new(),
            sha512: None,
        }
    }
}

impl DownloadPlan {
    pub(super) fn next_candidate(
        &self,
        registry: &MirrorRegistry,
        active: &[ActiveMirrorSnapshot],
        attempted: &HashSet<(&'static str, String)>,
    ) -> Option<(ActiveMirrorSnapshot, String)> {
        for raw in std::iter::once(&self.item.url).chain(&self.fallback_urls) {
            let Ok(url) = url::Url::parse(raw) else {
                continue;
            };
            if !matches!(url.scheme(), "http" | "https") {
                continue;
            }
            let owner = registry.explicit_provider(&url);
            for snap in active {
                let target = if let Some(id) = owner {
                    if snap.mirror.id() != id {
                        continue;
                    }
                    raw.clone()
                } else if self.item.allow_mirrors {
                    let Some(rewritten) = snap.mirror.rewrite_url(raw, self.item.asset_kind) else {
                        continue;
                    };
                    rewritten
                } else {
                    if !snap.mirror.is_official() {
                        continue;
                    }
                    raw.clone()
                };
                if !attempted.contains(&(snap.mirror.id(), target.clone())) {
                    return Some((snap.clone(), target));
                }
            }
        }
        None
    }
}
