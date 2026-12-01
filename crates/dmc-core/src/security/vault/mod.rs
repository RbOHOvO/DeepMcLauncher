//! 跨平台零弹窗私有凭据保险箱（`CredentialVault`，`<AppDir>/credentials.enc`，守卫 INV-04）。
//!
//! - 密钥模型：Unix 采用强制 `0600` 权限的 `credentials.key`；Windows 采用绑定当前登录用户的免弹窗 DPAPI（`credentials.key.dpapi`）+ 受保护唯一当前用户 DACL；
//! - 载荷加密：每次写入随机 16 字节盐经 `HKDF-SHA256` 派生密钥 + 随机 24 字节 Nonce `XChaCha20-Poly1305` 认证加密，不在调用间缓存明文表。

mod batch;
#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

/// 指定一次原子保管库更新中的操作。
pub use batch::VaultOp;

#[cfg(unix)]
use unix::{create_private, open_private, prepare_app_dir};
#[cfg(windows)]
use windows::{create_private, open_private, prepare_app_dir};

use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use fs2::FileExt;
use hkdf::Hkdf;
use rand::{rngs::OsRng, RngCore};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use zeroize::{ZeroizeOnDrop, Zeroizing};

use super::redactor::Redactor;
use crate::error::{DmcError, DmcResult, ErrorCode};
use crate::types::RedactedSecret;

#[cfg(unix)]
/// 平台保管库密钥文件名。
pub(super) const KEY_FILE: &str = "credentials.key";
#[cfg(windows)]
/// 平台保管库密钥文件名。
pub(super) const KEY_FILE: &str = "credentials.key.dpapi";
const DATA_FILE: &str = "credentials.enc";
const HEADER_LEN: usize = 45;
const FORMAT: &[u8; 5] = b"DMCC\x01";
const HKDF_INFO: &[u8] = b"deepminecraft.credentials.v1";

#[derive(Serialize, Deserialize, ZeroizeOnDrop)]
#[serde(transparent)]
/// 加密载荷中可在析构时清零的字符串。
pub(super) struct StoredValue(
    /// 条目明文。
    pub(super) String,
);
/// 保管库键值表。
pub(super) type Entries = BTreeMap<String, StoredValue>;
/// 析构时清零的主密钥。
pub(super) type MasterKey = Zeroizing<[u8; 32]>;

/// 负责 `<AppDir>/credentials.enc` 排他加锁、实时加解密与 `Redactor` 联动登记的凭据保险箱句柄。
#[derive(Clone)]
pub struct CredentialVault {
    /// 保管库的规范目录。
    pub(super) dir: PathBuf,
    /// 应用共用的脱敏器。
    pub(super) redactor: Arc<Redactor>,
}

impl fmt::Debug for CredentialVault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CredentialVault").finish_non_exhaustive()
    }
}

impl CredentialVault {
    /// 打开或首次初始化凭据保险箱，并将历史全部密文条目一次性批量登记进共享 `Redactor`。
    pub fn open(app_dir: impl AsRef<Path>, redactor: Arc<Redactor>) -> DmcResult<Self> {
        prepare_app_dir(app_dir.as_ref())?;
        let vault = Self {
            dir: fs::canonicalize(app_dir.as_ref())?,
            redactor,
        };
        let _lock = vault.lock()?;
        let key_path = vault.dir.join(KEY_FILE);
        let data_path = vault.dir.join(DATA_FILE);
        let has_data = match fs::symlink_metadata(&data_path) {
            Ok(_) => true,
            Err(err) if err.kind() == io::ErrorKind::NotFound => false,
            Err(err) => return Err(err.into()),
        };
        let key = match read_key(&key_path) {
            Err(err) if !has_data && err.code == ErrorCode::NotFound => {
                let mut key = MasterKey::default();
                random_bytes(&mut *key)?;
                #[cfg(windows)]
                atomic_write(&key_path, &windows::protect_key(key.as_slice())?)?;
                #[cfg(unix)]
                atomic_write(&key_path, key.as_slice())?;
                key
            }
            other => other?,
        };
        if has_data {
            let entries = vault.load_entries(&key)?;
            vault.register_values(
                entries
                    .iter()
                    .map(|(id, value)| (id.as_str(), "secret", value.0.as_str())),
            )?;
        } else {
            vault.save(&key, &Entries::new())?;
        }
        Ok(vault)
    }

    /// 同步解密并读取单个键对应的私密值（仅确保目标值自身已登记至 `Redactor`，避免重复全库重建自动机）。
    pub fn get(&self, id: &str) -> DmcResult<Option<RedactedSecret>> {
        let _lock = self.lock()?;
        let entries = self.load_entries(&read_key(&self.dir.join(KEY_FILE))?)?;
        let found = entries
            .get(id)
            .map(|value| RedactedSecret::new(value.0.clone()));
        if let Some(secret) = &found {
            self.register_values([(id, "secret", secret.expose_secret())])?;
        }
        Ok(found)
    }

    /// 同步写入或覆盖单个私密键值（自动登记至 `Redactor` 并用全新随机盐与 Nonce 重加密整库）。
    pub fn set(&self, id: &str, value: RedactedSecret) -> DmcResult<()> {
        self.update_batch(&[VaultOp::set(id, value)]).map(|_| ())
    }

    /// 同步删除单个私密键，返回该键原先是否存在。
    pub fn remove(&self, id: &str) -> DmcResult<bool> {
        Ok(self.update_batch(&[VaultOp::remove(id)])? > 0)
    }

    /// 批量登记原始值和旧版 JSON 封装中的敏感字段。
    fn register_values<'a>(
        &self,
        values: impl IntoIterator<Item = (&'a str, &'a str, &'a str)>,
    ) -> DmcResult<()> {
        use serde_json::Value;
        let mut batch = Vec::new();
        let mut nested = Vec::new();
        for (id, kind, raw) in values {
            if id.ends_with(":origin") {
                continue;
            }
            batch.push((kind, raw));
            if let Ok(mut fields) = serde_json::from_str::<serde_json::Map<String, Value>>(raw) {
                for field in ["api_key", "access_token", "refresh_token", "secret"] {
                    if let Some(Value::String(value)) = fields.remove(field) {
                        nested.push((kind, Zeroizing::new(value)));
                    }
                }
            }
        }
        batch.extend(nested.iter().map(|(kind, value)| (*kind, value.as_str())));
        self.redactor.try_register_batch(&batch)
    }

    /// 获取保管库排他文件锁。
    pub(super) fn lock(&self) -> DmcResult<File> {
        let path = self.dir.join(".credentials.lock");
        let file = match open_private(&path) {
            Err(err) if err.code == ErrorCode::NotFound => match create_private(&path) {
                Ok(file) => file,
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => open_private(&path)?,
                Err(err) => return Err(private_io_error(err)),
            },
            other => other?,
        };
        FileExt::lock_exclusive(&file)?;
        Ok(file)
    }

    /// 解密并解析条目。
    pub(super) fn load_entries(&self, key: &MasterKey) -> DmcResult<Entries> {
        let mut bytes = Vec::new();
        open_private(&self.dir.join(DATA_FILE))?.read_to_end(&mut bytes)?;
        if bytes.len() < HEADER_LEN + 16 || !bytes.starts_with(FORMAT) {
            return Err(invalid_payload());
        }
        let (header, ciphertext) = bytes.split_at(HEADER_LEN);
        let cipher = cipher(key, &header[5..21])?;
        let decoded = Zeroizing::new(
            cipher
                .decrypt(
                    XNonce::from_slice(&header[21..]),
                    Payload {
                        msg: ciphertext,
                        aad: header,
                    },
                )
                .map_err(|_| invalid_payload())?,
        );
        serde_json::from_slice(&decoded).map_err(|_| invalid_payload())
    }

    /// 加密并原子保存条目。
    pub(super) fn save(&self, key: &MasterKey, entries: &Entries) -> DmcResult<()> {
        let mut header = [0; HEADER_LEN];
        header[..5].copy_from_slice(FORMAT);
        random_bytes(&mut header[5..])?;
        let cipher = cipher(key, &header[5..21])?;
        let plaintext = Zeroizing::new(
            serde_json::to_vec(entries)
                .map_err(|_| DmcError::internal("Cannot encode credentials"))?,
        );
        let encrypted = cipher
            .encrypt(
                XNonce::from_slice(&header[21..]),
                Payload {
                    msg: &plaintext,
                    aad: &header,
                },
            )
            .map_err(|_| DmcError::internal("Cannot encrypt credentials"))?;
        let mut bytes = Vec::with_capacity(header.len() + encrypted.len());
        bytes.extend_from_slice(&header);
        bytes.extend_from_slice(&encrypted);
        atomic_write(&self.dir.join(DATA_FILE), &bytes)
    }
}

fn cipher(key: &MasterKey, salt: &[u8]) -> DmcResult<XChaCha20Poly1305> {
    let mut derived = Zeroizing::new([0u8; 32]);
    Hkdf::<Sha256>::new(Some(salt), key.as_slice())
        .expand(HKDF_INFO, &mut *derived)
        .map_err(|_| DmcError::internal("Credential key derivation failed"))?;
    Ok(XChaCha20Poly1305::new((&*derived).into()))
}

fn invalid_payload() -> DmcError {
    DmcError::auth_failed("Credential vault is damaged or its key does not match")
}

fn private_io_error(err: io::Error) -> DmcError {
    if err.kind() == io::ErrorKind::PermissionDenied {
        DmcError::credentials_insecure(
            "The current user cannot securely access the credential file",
        )
    } else {
        err.into()
    }
}

fn random_bytes(bytes: &mut [u8]) -> DmcResult<()> {
    OsRng
        .try_fill_bytes(bytes)
        .map_err(|_| DmcError::internal("System randomness unavailable"))
}

/// 读取并解封主密钥。
pub(super) fn read_key(path: &Path) -> DmcResult<MasterKey> {
    let mut input = Zeroizing::new(Vec::new());
    open_private(path)?.read_to_end(&mut input)?;
    #[cfg(windows)]
    let input = windows::unprotect_key(&input)?;
    let mut key = MasterKey::default();
    if input.len() != key.len() {
        return Err(invalid_payload());
    }
    key.copy_from_slice(&input);
    Ok(key)
}

fn atomic_write(path: &Path, bytes: &[u8]) -> DmcResult<()> {
    let dir = path.parent().expect("vault file has a directory");
    let mut suffix = [0; 16];
    random_bytes(&mut suffix)?;
    let temp = dir.join(format!(".credentials-{}.tmp", hex::encode(suffix)));
    let mut file = create_private(&temp).map_err(private_io_error)?;
    let result = (|| -> DmcResult<()> {
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        #[cfg(windows)]
        windows::replace_file_write_through(&temp, path)?;
        #[cfg(unix)]
        {
            fs::rename(&temp, path)?;
            File::open(dir)?.sync_all()?;
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

#[cfg(test)]
#[path = "../tests/vault.rs"]
mod tests;
