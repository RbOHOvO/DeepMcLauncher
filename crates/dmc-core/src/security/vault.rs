//! Authenticated, current-user credential storage. No decrypted snapshot is cached between calls.

#[cfg(windows)]
mod windows;

use std::collections::BTreeMap;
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
const KEY_FILE: &str = "credentials.key";
#[cfg(windows)]
const KEY_FILE: &str = "credentials.key.dpapi";
const DATA_FILE: &str = "credentials.enc";
const HEADER_LEN: usize = 45;
const FORMAT: &[u8; 5] = b"DMCC\x01";
const HKDF_INFO: &[u8] = b"deepminecraft.credentials.v1";

#[derive(Serialize, Deserialize, ZeroizeOnDrop)]
#[serde(transparent)]
struct StoredValue(String);
type Entries = BTreeMap<String, StoredValue>;
type MasterKey = Zeroizing<[u8; 32]>;

pub struct CredentialVault {
    dir: PathBuf,
    redactor: Arc<Redactor>,
}

impl CredentialVault {
    /// Opens or initializes the vault and registers recovered values with the shared redactor.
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
            vault.load(&key)?;
        } else {
            vault.save(&key, &Entries::new())?;
        }
        Ok(vault)
    }

    pub fn get(&self, id: &str) -> DmcResult<Option<RedactedSecret>> {
        let _lock = self.lock()?;
        let entries = self.load(&read_key(&self.dir.join(KEY_FILE))?)?;
        Ok(entries
            .get(id)
            .map(|value| RedactedSecret::new(value.0.clone())))
    }

    pub fn set(&self, id: &str, value: RedactedSecret) -> DmcResult<()> {
        self.redactor.register("secret", value.expose_secret());
        let _lock = self.lock()?;
        let key = read_key(&self.dir.join(KEY_FILE))?;
        let mut entries = self.load(&key)?;
        entries.insert(id.to_owned(), StoredValue(value.expose_secret().to_owned()));
        self.save(&key, &entries)
    }

    pub fn remove(&self, id: &str) -> DmcResult<bool> {
        let _lock = self.lock()?;
        let key = read_key(&self.dir.join(KEY_FILE))?;
        let mut entries = self.load(&key)?;
        let removed = entries.remove(id).is_some();
        if removed {
            self.save(&key, &entries)?;
        }
        Ok(removed)
    }

    // The lock inode is never replaced. Readers and writers open fresh handles, including when
    // two launcher processes initialize the same directory at the same time.
    fn lock(&self) -> DmcResult<File> {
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

    fn load(&self, key: &MasterKey) -> DmcResult<Entries> {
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
        let entries: Entries = serde_json::from_slice(&decoded).map_err(|_| invalid_payload())?;
        for value in entries.values() {
            self.redactor.register("secret", &value.0);
        }
        Ok(entries)
    }

    fn save(&self, key: &MasterKey, entries: &Entries) -> DmcResult<()> {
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

fn read_key(path: &Path) -> DmcResult<MasterKey> {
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
        fs::rename(&temp, path)?;
        #[cfg(unix)]
        File::open(dir)?.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

fn prepare_app_dir(path: &Path) -> DmcResult<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
        builder.mode(0o700).create(path)?;
        let dir = File::options()
            .read(true)
            .custom_flags(PRIVATE_READ_FLAGS)
            .open(path)
            .map_err(|_| {
                DmcError::credentials_insecure("Cannot open the private credential directory")
            })?;
        let meta = dir.metadata()?;
        if !meta.is_dir() || meta.uid() != effective_user() {
            return Err(DmcError::credentials_insecure(
                "Expected a directory owned by the current user",
            ));
        }
        dir.set_permissions(fs::Permissions::from_mode(0o700))?;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        builder.create(path)?;
        let meta = fs::symlink_metadata(path)?;
        if !meta.is_dir() || meta.file_attributes() & 0x400 != 0 {
            return Err(DmcError::credentials_insecure(
                "Invalid credential directory",
            ));
        }
    }
    Ok(())
}

#[cfg(unix)]
fn effective_user() -> u32 {
    unsafe extern "C" {
        fn geteuid() -> u32;
    }
    // POSIX geteuid takes no arguments and always succeeds.
    unsafe { geteuid() }
}

#[cfg(unix)]
fn create_private(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let file = File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    // A restrictive umask can remove owner permissions at creation. Restore the exact private
    // mode on the new descriptor before publishing any bytes.
    file.set_permissions(fs::Permissions::from_mode(0o600))?;
    Ok(file)
}

// O_NOFOLLOW | O_NONBLOCK. Linux defines these in architecture-specific UAPI headers.
#[cfg(target_os = "macos")]
const PRIVATE_READ_FLAGS: i32 = 0x100 | 4;
#[cfg(target_os = "linux")]
const PRIVATE_READ_FLAGS: i32 = {
    let nofollow = if cfg!(any(
        target_arch = "arm",
        target_arch = "aarch64",
        target_arch = "powerpc",
        target_arch = "powerpc64"
    )) {
        0x8000
    } else {
        0x20000
    };
    let nonblock = if cfg!(any(
        target_arch = "mips",
        target_arch = "mips64",
        target_arch = "mips32r6",
        target_arch = "mips64r6"
    )) {
        0x80
    } else if cfg!(any(target_arch = "sparc", target_arch = "sparc64")) {
        0x4000
    } else {
        0x800
    };
    nofollow | nonblock
};

#[cfg(unix)]
fn open_private(path: &Path) -> DmcResult<File> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let owner = effective_user();
    let valid =
        |meta: &fs::Metadata| meta.is_file() && meta.uid() == owner && meta.mode() & 0o077 == 0;
    let insecure = || {
        DmcError::credentials_insecure("Expected a private regular file owned by the current user")
            .with_hint("Restore ownership and use chmod 600 on the credential file.")
    };
    let before = fs::symlink_metadata(path)?;
    if !valid(&before) {
        return Err(insecure());
    }
    let file = File::options()
        .read(true)
        .custom_flags(PRIVATE_READ_FLAGS)
        .open(path)
        .map_err(private_io_error)?;
    let opened = file.metadata()?;
    if !valid(&opened) || (before.dev(), before.ino()) != (opened.dev(), opened.ino()) {
        return Err(insecure());
    }
    Ok(file)
}

#[cfg(windows)]
use windows::{create_private, open_private};

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;
    use tempfile::tempdir;

    fn open(dir: &Path) -> CredentialVault {
        CredentialVault::open(dir, Arc::new(Redactor::default())).unwrap()
    }

    #[test]
    fn roundtrip_encrypts_and_registers_on_write_and_reopen() {
        let dir = tempdir().unwrap();
        let value = "vault-test-value+2026";
        let vault = open(dir.path());
        assert!(vault.get("provider").unwrap().is_none());
        vault.set("provider", RedactedSecret::new(value)).unwrap();
        assert_eq!(vault.redactor.redact_line(value), "<REDACTED:secret>");
        let data = fs::read(dir.path().join(DATA_FILE)).unwrap();
        assert_eq!(&data[..5], b"DMCC\x01");
        assert!(!data.windows(value.len()).any(|w| w == value.as_bytes()));
        let decoded = cipher(&read_key(&dir.path().join(KEY_FILE)).unwrap(), &data[5..21])
            .unwrap()
            .decrypt(
                XNonce::from_slice(&data[21..45]),
                Payload {
                    msg: &data[45..],
                    aad: &data[..45],
                },
            )
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&decoded).unwrap(),
            serde_json::json!({"provider": value})
        );
        let reopened = open(dir.path());
        assert_eq!(reopened.redactor.redact_line(value), "<REDACTED:secret>");
        assert_eq!(
            reopened.get("provider").unwrap().unwrap().expose_secret(),
            value
        );
        reopened
            .set("provider", RedactedSecret::new(value))
            .unwrap();
        let rewritten = fs::read(dir.path().join(DATA_FILE)).unwrap();
        assert_ne!(&rewritten[5..21], &data[5..21]);
        assert_ne!(&rewritten[21..45], &data[21..45]);
        assert!(vault.remove("provider").unwrap());
        assert!(!reopened.remove("provider").unwrap());
    }

    #[test]
    fn corrupted_version_salt_nonce_and_tag_are_rejected_before_updates() {
        let dir = tempdir().unwrap();
        let vault = open(dir.path());
        let path = dir.path().join(DATA_FILE);
        let original = fs::read(&path).unwrap();
        for offset in [0, 4, 5, 21, 45, original.len() - 1] {
            let mut damaged = original.clone();
            damaged[offset] ^= 1;
            fs::write(&path, &damaged).unwrap();
            assert!(vault.set("one", RedactedSecret::new("example")).is_err());
            assert_eq!(fs::read(&path).unwrap(), damaged);
        }
        fs::write(&path, b"DMCC\x01").unwrap();
        assert!(vault.get("one").is_err());
        fs::remove_file(dir.path().join(KEY_FILE)).unwrap();
        assert!(CredentialVault::open(dir.path(), Arc::new(Redactor::default())).is_err());
        assert!(!dir.path().join(KEY_FILE).exists());
    }

    #[test]
    fn simultaneous_initialization_and_updates_preserve_both_handles_writes() {
        let dir = tempdir().unwrap();
        let barrier = Barrier::new(2);
        std::thread::scope(|scope| {
            for id in ["alpha", "beta"] {
                let barrier = &barrier;
                let path = dir.path();
                scope.spawn(move || {
                    barrier.wait();
                    let vault = open(path);
                    for i in 0..5 {
                        vault
                            .set(&format!("{id}-{i}"), RedactedSecret::new(id))
                            .unwrap();
                    }
                });
            }
        });
        let vault = open(dir.path());
        for id in ["alpha", "beta"] {
            for i in 0..5 {
                assert_eq!(
                    vault
                        .get(&format!("{id}-{i}"))
                        .unwrap()
                        .unwrap()
                        .expose_secret(),
                    id
                );
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn every_read_rechecks_mode_and_rejects_symlinks_for_key_and_payload() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let dir = tempdir().unwrap();
        let vault = open(dir.path());
        for name in [KEY_FILE, DATA_FILE] {
            let path = dir.path().join(name);
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
            fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
            assert_eq!(
                vault.get("any").unwrap_err().code,
                ErrorCode::CredentialsInsecurePermissions
            );
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
            let moved = path.with_extension("bak");
            fs::rename(&path, &moved).unwrap();
            symlink(&moved, &path).unwrap();
            assert_eq!(
                vault.get("any").unwrap_err().code,
                ErrorCode::CredentialsInsecurePermissions
            );
            fs::remove_file(&path).unwrap();
            fs::rename(moved, path).unwrap();
        }
        assert_eq!(fs::metadata(dir.path().join(KEY_FILE)).unwrap().len(), 32);
    }

    #[cfg(unix)]
    #[test]
    fn standalone_vault_initialization_privatises_app_dir_and_rejects_redirection() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let tmp = tempdir().unwrap();
        let dir = tmp.path().join("app");
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        open(&dir);
        assert_eq!(
            fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        let alias = tmp.path().join("alias");
        symlink(&dir, &alias).unwrap();
        let result = CredentialVault::open(&alias, Arc::new(Redactor::default()));
        assert_eq!(
            result.err().unwrap().code,
            ErrorCode::CredentialsInsecurePermissions
        );
    }

    #[cfg(windows)]
    #[test]
    fn current_user_dpapi_and_extra_ace_rejection_for_both_files() {
        use std::process::Command;
        for name in [KEY_FILE, DATA_FILE] {
            let dir = tempdir().unwrap();
            let vault = open(dir.path());
            let wrapped = fs::read(dir.path().join(KEY_FILE)).unwrap();
            let master = windows::unprotect_key(&wrapped).unwrap();
            assert_eq!(master.len(), 32);
            assert_ne!(wrapped.as_slice(), master.as_slice());
            let changed = Command::new("icacls.exe")
                .arg(dir.path().join(name))
                .args(["/grant", "*S-1-1-0:(R)"])
                .output()
                .unwrap();
            assert!(changed.status.success());
            assert_eq!(
                vault.get("any").unwrap_err().code,
                ErrorCode::CredentialsInsecurePermissions
            );
        }
    }
}
