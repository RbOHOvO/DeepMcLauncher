//! Atomic batch operations (`VaultOp`, `get_many`, `update_batch`) and `spawn_blocking` async wrappers
//! for [`CredentialVault`] (A5, B2, B4).
//! 凭据保险箱批量事务与阻塞池异步封装：单次加锁、单次解密、单次落盘提交。

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

use super::{read_key, CredentialVault, StoredValue, KEY_FILE};
use crate::error::{DmcError, DmcResult};
use crate::security::Redactor;
use crate::types::RedactedSecret;

/// Single entry mutation within an atomic [`CredentialVault::update_batch`] transaction.
#[derive(Clone)]
pub enum VaultOp {
    /// Insert or overwrite `key` with `value` and register `value` in `Redactor` as `"secret"`.
    Set { key: String, value: RedactedSecret },
    /// Insert or overwrite `key` with `value`, registering `value` under `redaction_kind` when `Some`
    /// (or skipping redactor registration for non-secret structured metadata when `None`).
    SetTagged {
        key: String,
        value: RedactedSecret,
        redaction_kind: Option<String>,
    },
    /// Remove `key` if present.
    Remove { key: String },
}

impl fmt::Debug for VaultOp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Set { key, .. } => f
                .debug_struct("Set")
                .field("key", key)
                .field("value", &"<REDACTED:secret>")
                .finish(),
            Self::SetTagged {
                key,
                redaction_kind,
                ..
            } => f
                .debug_struct("SetTagged")
                .field("key", key)
                .field("value", &"<REDACTED:secret>")
                .field("redaction_kind", redaction_kind)
                .finish(),
            Self::Remove { key } => f.debug_struct("Remove").field("key", key).finish(),
        }
    }
}

impl VaultOp {
    pub fn set(key: impl Into<String>, value: RedactedSecret) -> Self {
        Self::Set {
            key: key.into(),
            value,
        }
    }

    pub fn set_tagged(
        key: impl Into<String>,
        value: RedactedSecret,
        redaction_kind: impl Into<String>,
    ) -> Self {
        Self::SetTagged {
            key: key.into(),
            value,
            redaction_kind: Some(redaction_kind.into()),
        }
    }

    pub fn set_unredacted(key: impl Into<String>, value: RedactedSecret) -> Self {
        Self::SetTagged {
            key: key.into(),
            value,
            redaction_kind: None,
        }
    }

    pub fn remove(key: impl Into<String>) -> Self {
        Self::Remove { key: key.into() }
    }
}

impl CredentialVault {
    /// Reads multiple keys atomically under a single file lock and single AEAD decryption (A5, B2).
    pub fn get_many<I, K>(&self, ids: I) -> DmcResult<BTreeMap<String, RedactedSecret>>
    where
        I: IntoIterator<Item = K>,
        K: AsRef<str>,
    {
        let requested: Vec<String> = ids.into_iter().map(|k| k.as_ref().to_owned()).collect();
        if requested.is_empty() {
            return Ok(BTreeMap::new());
        }
        let _lock = self.lock()?;
        let entries = self.load_entries(&read_key(&self.dir.join(KEY_FILE))?)?;
        let mut results = BTreeMap::new();
        for id in requested {
            if let Some(stored) = entries.get(&id) {
                results.insert(id, RedactedSecret::new(stored.0.clone()));
            }
        }
        let batch: Vec<(&str, &str)> = results
            .values()
            .map(|secret| ("secret", secret.expose_secret()))
            .collect();
        self.redactor.register_batch(&batch);
        Ok(results)
    }

    /// Applies a batch of insertions/updates/removals under one lock, one decryption, and one commit (A5).
    pub fn update_batch(&self, ops: &[VaultOp]) -> DmcResult<usize> {
        if ops.is_empty() {
            return Ok(0);
        }
        let to_register: Vec<(&str, &str)> = ops
            .iter()
            .filter_map(|op| match op {
                VaultOp::Set { value, .. } => Some(("secret", value.expose_secret())),
                VaultOp::SetTagged {
                    value,
                    redaction_kind: Some(kind),
                    ..
                } => Some((kind.as_str(), value.expose_secret())),
                VaultOp::SetTagged {
                    redaction_kind: None,
                    ..
                }
                | VaultOp::Remove { .. } => None,
            })
            .collect();
        self.redactor.register_batch(&to_register);

        let _lock = self.lock()?;
        let key = read_key(&self.dir.join(KEY_FILE))?;
        let mut entries = self.load_entries(&key)?;
        let mut changed = 0_usize;
        let mut dirty = false;

        for op in ops {
            match op {
                VaultOp::Set { key: id, value } | VaultOp::SetTagged { key: id, value, .. } => {
                    entries.insert(id.clone(), StoredValue(value.expose_secret().to_owned()));
                    changed += 1;
                    dirty = true;
                }
                VaultOp::Remove { key: id } => {
                    if entries.remove(id).is_some() {
                        changed += 1;
                        dirty = true;
                    }
                }
            }
        }

        if dirty {
            self.save(&key, &entries)?;
        }
        Ok(changed)
    }

    // ── Blocking-Pool Friendly Async Wrappers (B2) ───────────────────────────

    pub async fn open_async(app_dir: PathBuf, redactor: Arc<Redactor>) -> DmcResult<Self> {
        tokio::task::spawn_blocking(move || Self::open(app_dir, redactor))
            .await
            .map_err(|err| DmcError::internal(format!("Vault open task failed: {err}")))?
    }

    pub async fn get_async(&self, id: impl Into<String>) -> DmcResult<Option<RedactedSecret>> {
        let vault = self.clone();
        let id = id.into();
        tokio::task::spawn_blocking(move || vault.get(&id))
            .await
            .map_err(|err| DmcError::internal(format!("Vault get task failed: {err}")))?
    }

    pub async fn get_many_async(
        &self,
        ids: Vec<String>,
    ) -> DmcResult<BTreeMap<String, RedactedSecret>> {
        let vault = self.clone();
        tokio::task::spawn_blocking(move || vault.get_many(ids))
            .await
            .map_err(|err| DmcError::internal(format!("Vault get_many task failed: {err}")))?
    }

    pub async fn set_async(&self, id: impl Into<String>, value: RedactedSecret) -> DmcResult<()> {
        let vault = self.clone();
        let id = id.into();
        tokio::task::spawn_blocking(move || vault.set(&id, value))
            .await
            .map_err(|err| DmcError::internal(format!("Vault set task failed: {err}")))?
    }

    pub async fn remove_async(&self, id: impl Into<String>) -> DmcResult<bool> {
        let vault = self.clone();
        let id = id.into();
        tokio::task::spawn_blocking(move || vault.remove(&id))
            .await
            .map_err(|err| DmcError::internal(format!("Vault remove task failed: {err}")))?
    }

    pub async fn update_batch_async(&self, ops: Vec<VaultOp>) -> DmcResult<usize> {
        let vault = self.clone();
        tokio::task::spawn_blocking(move || vault.update_batch(&ops))
            .await
            .map_err(|err| DmcError::internal(format!("Vault update_batch task failed: {err}")))?
    }
}
