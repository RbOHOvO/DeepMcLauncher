//! 凭据保险箱原子批量事务（`VaultOp` / `get_many` / `update_batch`）与 Tokio 阻塞池异步封装。
//!
//! 保证同一账号的多枚子键（`access_token`、`refresh_token`、`client_token`、`meta`）在单次加锁、
//! 单次解密、单次重加密写穿中原子提交，彻底消除多次独立刷盘导致的新旧混合半残风险。

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

use super::{read_key, CredentialVault, StoredValue, KEY_FILE};
use crate::error::{DmcError, DmcResult};
use crate::security::Redactor;
use crate::types::RedactedSecret;

/// `CredentialVault::update_batch` 原子批量事务中的单条键值变更指令。
#[derive(Clone)]
pub enum VaultOp {
    /// 写入或覆盖 `key`，并将秘密值以默认 `"secret"` 标签登记到 `Redactor`。
    Set {
        /// 凭据键名。
        key: String,
        /// 待加密保存的秘密值。
        value: RedactedSecret,
    },
    /// 写入或覆盖 `key`，按自定义 `redaction_kind` 登记脱敏词典（`None` 用于非秘密 JSON 元数据以跳过登记）。
    SetTagged {
        /// 凭据键名。
        key: String,
        /// 待加密保存的条目值。
        value: RedactedSecret,
        /// 可选脱敏占位标签（如 `Some("mc_token")`）。
        redaction_kind: Option<String>,
    },
    /// 若存在 `key` 则将其从凭据箱中移除。
    Remove {
        /// 待移除的凭据键名。
        key: String,
    },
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
    /// 构造默认 `"secret"` 脱敏标签的写入指令。
    pub fn set(key: impl Into<String>, value: RedactedSecret) -> Self {
        Self::Set {
            key: key.into(),
            value,
        }
    }

    /// 构造携带指定脱敏标签（如 `"mc_token"`、`"refresh_token"`）的写入指令。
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

    /// 构造不注入脱敏词典的非敏感关联元数据写入指令。
    pub fn set_unredacted(key: impl Into<String>, value: RedactedSecret) -> Self {
        Self::SetTagged {
            key: key.into(),
            value,
            redaction_kind: None,
        }
    }

    /// 构造删除指定键的指令。
    pub fn remove(key: impl Into<String>) -> Self {
        Self::Remove { key: key.into() }
    }
}

impl CredentialVault {
    /// 在单次排他锁与单次 AEAD 解密中批量读取多个凭据键。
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

    /// 在单次加锁、单次解密、单次重加密写穿中原子应用一批增删改指令，返回实际变更条数。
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

    // ── Tokio 阻塞池异步封装（防文件锁等待与磁盘刷盘阻塞异步工作线程）──────────

    /// 在 Tokio 阻塞池中打开或初始化凭据保险箱。
    pub async fn open_async(app_dir: PathBuf, redactor: Arc<Redactor>) -> DmcResult<Self> {
        tokio::task::spawn_blocking(move || Self::open(app_dir, redactor))
            .await
            .map_err(|err| DmcError::internal(format!("Vault open task failed: {err}")))?
    }

    /// 在 Tokio 阻塞池中读取单个凭据键。
    pub async fn get_async(&self, id: impl Into<String>) -> DmcResult<Option<RedactedSecret>> {
        let vault = self.clone();
        let id = id.into();
        tokio::task::spawn_blocking(move || vault.get(&id))
            .await
            .map_err(|err| DmcError::internal(format!("Vault get task failed: {err}")))?
    }

    /// 在 Tokio 阻塞池中原子批量读取多个凭据键。
    pub async fn get_many_async(
        &self,
        ids: Vec<String>,
    ) -> DmcResult<BTreeMap<String, RedactedSecret>> {
        let vault = self.clone();
        tokio::task::spawn_blocking(move || vault.get_many(ids))
            .await
            .map_err(|err| DmcError::internal(format!("Vault get_many task failed: {err}")))?
    }

    /// 在 Tokio 阻塞池中写入或覆盖单个凭据键。
    pub async fn set_async(&self, id: impl Into<String>, value: RedactedSecret) -> DmcResult<()> {
        let vault = self.clone();
        let id = id.into();
        tokio::task::spawn_blocking(move || vault.set(&id, value))
            .await
            .map_err(|err| DmcError::internal(format!("Vault set task failed: {err}")))?
    }

    /// 在 Tokio 阻塞池中删除单个凭据键。
    pub async fn remove_async(&self, id: impl Into<String>) -> DmcResult<bool> {
        let vault = self.clone();
        let id = id.into();
        tokio::task::spawn_blocking(move || vault.remove(&id))
            .await
            .map_err(|err| DmcError::internal(format!("Vault remove task failed: {err}")))?
    }

    /// 在 Tokio 阻塞池中执行原子批量增删改事务。
    pub async fn update_batch_async(&self, ops: Vec<VaultOp>) -> DmcResult<usize> {
        let vault = self.clone();
        tokio::task::spawn_blocking(move || vault.update_batch(&ops))
            .await
            .map_err(|err| DmcError::internal(format!("Vault update_batch task failed: {err}")))?
    }
}
