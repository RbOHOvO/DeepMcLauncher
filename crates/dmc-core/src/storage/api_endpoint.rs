//! 本机 HTTP API 端点发现文件的私有创建、原子发布与按进程清理。

use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use rand::{rngs::OsRng, RngCore};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use ulid::Ulid;

use super::metadata_dir::MetadataDir;
use super::paths::ensure_tree;
use super::workspace::BoundFile;
use super::HASH_BUFFER_BYTES;
use crate::error::{DmcError, DmcResult, ErrorCode};

const ENDPOINT_FILENAME: &str = "api.json";
const ENDPOINT_MAX_BYTES: u64 = 4096;
static ENDPOINT_MUTATION: Mutex<()> = Mutex::new(());

/// 桌面端发布给本机 CLI 的连接信息。
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiEndpointInfo {
    /// 回环 HTTP 服务端口。
    pub port: u16,
    /// 本机 HTTP Bearer 口令。
    pub token: String,
    /// 发布端点的桌面进程 PID。
    pub pid: u32,
    /// 桌面进程版本。
    pub version: String,
}

impl fmt::Debug for ApiEndpointInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ApiEndpointInfo")
            .field("port", &self.port)
            .field("token", &"<REDACTED:api_token>")
            .field("pid", &self.pid)
            .field("version", &self.version)
            .finish()
    }
}

/// Private discovery record. Older publishers omit the optional process birth timestamp.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiEndpoint {
    #[serde(flatten)]
    pub info: ApiEndpointInfo,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process_birth_ns: Option<u64>,
}

impl ApiEndpoint {
    /// Returns false only for a definitely dead owner. Ambiguity and reuse fail closed.
    pub fn owner_is_live(&self) -> DmcResult<bool> {
        use crate::mc::launcher::process_identity::{observe_process, ProcessIdentity};
        match observe_process(self.info.pid) {
            ProcessIdentity::Gone => Ok(false),
            ProcessIdentity::Started(ns)
                if self
                    .process_birth_ns
                    .is_none_or(|birth| Some(birth) == u64::try_from(ns).ok()) =>
            {
                Ok(true)
            }
            _ => Err(DmcError::conflict(
                "Cannot verify the recorded desktop process identity",
            )),
        }
    }
}

/// Stable local identity for comparing canonical roots without disclosing a user path.
pub fn data_root_identity(root: &Path) -> DmcResult<[u8; 32]> {
    Ok(Sha256::digest(root.canonicalize()?.as_os_str().as_encoded_bytes()).into())
}

/// 生成 32 字节系统随机口令，编码为 64 位小写十六进制字符串。
pub fn generate_api_token() -> String {
    let mut bytes = [0; 32];
    OsRng.fill_bytes(&mut bytes);
    hex::encode(bytes)
}

/// 在持有应用排他锁的桌面进程中原子发布 `run/api.json`。
pub fn write_api_endpoint(app_dir: &Path, info: &ApiEndpointInfo) -> DmcResult<PathBuf> {
    let process_birth_ns =
        crate::mc::launcher::process_identity::query_proc_start_time_ns(info.pid)
            .and_then(|ns| u64::try_from(ns).ok());
    let bytes = serde_json::to_vec(&ApiEndpoint {
        info: info.clone(),
        process_birth_ns,
    })?;
    let _guard = endpoint_lock()?;
    check_size(&bytes)?;
    ensure_tree(app_dir, &["run"])?;
    let run = run_dir(app_dir)?;
    let dir = app_dir.join("run");
    let temporary_name = format!(".{}.tmp", Ulid::new());
    let mut file = create_private(&dir.join(&temporary_name))?;
    let result = (|| {
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);
        run.rename(&temporary_name, ENDPOINT_FILENAME)
    })();
    if result.is_err() {
        let _ = run.unlink(&temporary_name);
    }
    result.map(|()| dir.join(ENDPOINT_FILENAME))
}

/// 读取私有端点文件，文件不存在时返回空。
pub fn read_api_endpoint(app_dir: &Path) -> DmcResult<Option<ApiEndpointInfo>> {
    Ok(read_api_endpoint_record(app_dir)?.map(|record| record.info))
}

/// Read both legacy discovery fields and the kernel process birth timestamp atomically.
pub fn read_api_endpoint_record(app_dir: &Path) -> DmcResult<Option<ApiEndpoint>> {
    match run_dir(app_dir) {
        Ok(run) => read_endpoint(&run, app_dir),
        Err(err) if err.code == ErrorCode::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

/// 在释放应用排他锁前清理本进程发布的端点文件。
pub fn remove_api_endpoint_if_pid(app_dir: &Path, pid: u32) -> DmcResult<()> {
    let _guard = endpoint_lock()?;
    let run = match run_dir(app_dir) {
        Ok(run) => run,
        Err(err) if err.code == ErrorCode::NotFound => return Ok(()),
        Err(err) => return Err(err),
    };
    if read_endpoint(&run, app_dir)?.is_some_and(|record| record.info.pid == pid) {
        run.unlink(ENDPOINT_FILENAME)?;
    }
    Ok(())
}

fn endpoint_lock() -> DmcResult<MutexGuard<'static, ()>> {
    ENDPOINT_MUTATION
        .lock()
        .map_err(|_| DmcError::internal("API endpoint lock was poisoned"))
}

fn run_dir(app_dir: &Path) -> DmcResult<MetadataDir> {
    Rc::new(MetadataDir::open(app_dir)?).child("run")
}

fn read_endpoint(run: &MetadataDir, app_dir: &Path) -> DmcResult<Option<ApiEndpoint>> {
    let before = match fs::symlink_metadata(app_dir.join("run").join(ENDPOINT_FILENAME)) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err.into()),
    };
    if !before.is_file() || super::paths::is_link(&before) {
        return Err(insecure_endpoint());
    }
    let (file, _) = match run.open_file(ENDPOINT_FILENAME) {
        Ok(opened) => opened,
        Err(err) if err.code == ErrorCode::NotFound => return Ok(None),
        Err(_) => return Err(insecure_endpoint()),
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        unsafe extern "C" {
            fn geteuid() -> u32;
        }
        // SAFETY: geteuid has no arguments and returns the caller's effective UID.
        let uid = unsafe { geteuid() };
        let after = file.metadata()?;
        if before.uid() != uid || after.uid() != uid || (before.mode() | after.mode()) & 0o077 != 0
        {
            return Err(insecure_endpoint());
        }
    }
    #[cfg(windows)]
    win_acl::validate(&file)?;
    let mut bytes = Vec::new();
    file.take(ENDPOINT_MAX_BYTES + 1).read_to_end(&mut bytes)?;
    check_size(&bytes)?;
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|_| DmcError::invalid_params("Invalid API endpoint file"))
}

fn check_size(bytes: &[u8]) -> DmcResult<()> {
    (bytes.len() as u64 <= ENDPOINT_MAX_BYTES)
        .then_some(())
        .ok_or_else(|| DmcError::invalid_params("API endpoint file is too large"))
}

fn insecure_endpoint() -> DmcError {
    DmcError::credentials_insecure("Expected a private regular API endpoint file")
}

#[cfg(unix)]
fn create_private(path: &Path) -> DmcResult<File> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let file = File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    file.set_permissions(fs::Permissions::from_mode(0o600))?;
    Ok(file)
}

#[cfg(windows)]
#[path = "api_endpoint_win.rs"]
mod win_acl;

#[cfg(windows)]
fn create_private(path: &Path) -> DmcResult<File> {
    win_acl::create(path)
}

pub(super) fn replace_stream(
    dir: &MetadataDir,
    path: &Path,
    write: impl FnOnce(&mut File) -> DmcResult<()>,
) -> DmcResult<()> {
    let target = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| DmcError::invalid_params("Invalid target filename"))?;
    let tmp = format!(".{}.tmp", Ulid::new());
    let mut file = dir.create_temp(&tmp)?;
    let result = (|| {
        write(&mut file)?;
        file.sync_all()?;
        drop(file);
        dir.rename(&tmp, target)
    })();
    if result.is_err() {
        let _ = dir.unlink(&tmp);
    }
    result
}
/// 在复制到临时文件时复核指纹，再原子发布。
pub(super) fn copy_verified(dest: &BoundFile, source: &mut File, sha: &str) -> DmcResult<()> {
    dest.replace_stream(|output| {
        if digest_stream(source, output)?.0 != sha {
            return Err(DmcError::hash_mismatch(
                "Backup content fingerprint differs",
            ));
        }
        Ok(())
    })
}
/// 逐块读取，返回同一批字节的 SHA-256 与长度。
pub(super) fn digest_stream(
    mut source: impl Read,
    mut output: impl Write,
) -> DmcResult<(String, u64)> {
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; HASH_BUFFER_BYTES];
    let mut size = 0;
    loop {
        match source.read(&mut buffer) {
            Ok(0) => return Ok((hex::encode(hasher.finalize()), size)),
            Ok(n) => {
                output.write_all(&buffer[..n])?;
                hasher.update(&buffer[..n]);
                size += n as u64;
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => return Err(err.into()),
        }
    }
}

pub(super) fn rename_with_retry(from: &Path, to: &Path) -> io::Result<()> {
    let rename = || {
        #[cfg(windows)]
        {
            super::metadata_dir::move_file_write_through(from, to, false)
        }
        #[cfg(unix)]
        {
            fs::rename(from, to)
        }
    };
    for delay in [50, 100, 200, 400] {
        match rename() {
            Ok(()) => return Ok(()),
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::PermissionDenied | io::ErrorKind::WouldBlock
                ) || (cfg!(windows) && matches!(err.raw_os_error(), Some(32 | 33))) =>
            {
                std::thread::sleep(Duration::from_millis(delay));
            }
            Err(err) => return Err(err),
        }
    }
    rename()
}

pub(super) struct Budget<W>(pub(super) W, pub(super) u64);
impl<W: Write> Write for Budget<W> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.len() as u64 > self.1 {
            return Err(io::Error::other(
                "Snapshot archive exceeds the 16 MiB limit",
            ));
        }
        let count = self.0.write(data)?;
        self.1 -= count as u64;
        Ok(count)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}
