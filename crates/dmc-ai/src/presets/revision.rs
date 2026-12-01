//! Bind the numeric editor revision to the full SHA-256 of the exact presets.toml bytes.

use dmc_core::{AppCore, DmcError, DmcResult};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const BINDING: &str = "ai.presets.edit_revision.v1";
const MAX_SAFE_JS_INTEGER: u64 = (1 << 53) - 1;

pub(super) fn fingerprint(bytes: &str) -> String {
    hex::encode(Sha256::digest(bytes.as_bytes()))
}

/// One durable binding per AppDir. All calls occur under the preset writer lock.
#[derive(Default, Deserialize, Serialize)]
pub(super) struct EditRevision {
    pub(super) revision: u64,
    sha256: String,
}

impl EditRevision {
    pub(super) fn load(core: &AppCore) -> DmcResult<Self> {
        match core.db()?.get(BINDING)? {
            Some(raw) => Ok(serde_json::from_str(&raw)?),
            None => Ok(Self::default()),
        }
    }

    pub(super) fn next(&self) -> DmcResult<u64> {
        if self.revision >= MAX_SAFE_JS_INTEGER {
            return Err(DmcError::conflict("预设修订已耗尽。"));
        }
        Ok(self.revision + 1)
    }

    pub(super) fn bind(&mut self, core: &AppCore, sha: &str, declared: u64) -> DmcResult<u64> {
        if self.sha256 != sha {
            let next = self.next()?;
            self.revision = if declared <= MAX_SAFE_JS_INTEGER {
                next.max(declared)
            } else {
                next
            };
            self.sha256 = sha.to_owned();
            core.db()?
                .set_with_ttl(BINDING, &serde_json::to_string(&self)?, None)?;
        }
        Ok(self.revision)
    }
}
