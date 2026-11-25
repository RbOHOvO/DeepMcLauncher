//! 安全枚举实例崩溃日志，并按启动时间及 JVM 进程筛选证据。

use std::fs::{self, File, Metadata};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::error::{DmcError, DmcResult};
use crate::storage::validate_id;
use crate::types::{ActiveRunRecord, RunState};

/// 一个经过筛选的实例内日志文件。
pub(super) struct Source {
    /// 相对实例根目录的日志路径。
    pub(super) path: PathBuf,
    /// 是否从文件末尾读取。
    pub(super) tail: bool,
    /// 是否为 JVM 原生崩溃报告。
    pub(super) native: bool,
    window: Option<RunWindow>,
}

impl Source {
    /// 打开日志并结合文件句柄再次核对时间与进程。
    pub(super) fn open(&self, root: &Path) -> io::Result<Option<File>> {
        let Some(file) = open_instance_file(root, &self.path)? else {
            return Ok(None);
        };
        if let Some(window) = self.window {
            if !window.matches(&self.path, &file.metadata()?, self.native) {
                return Ok(None);
            }
        }
        Ok(Some(file))
    }
}

/// 检查实例文件或目录，拒绝软链及重解析点。
pub(super) fn instance_metadata(
    root: &Path,
    relative: &Path,
    dir: bool,
) -> io::Result<Option<Metadata>> {
    let mut path = root.to_owned();
    let mut parts = relative.components().peekable();
    while let Some(std::path::Component::Normal(part)) = parts.next() {
        path.push(part);
        let meta = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        if is_link(&meta) {
            return Ok(None);
        }
        if parts.peek().is_none() {
            return Ok((if dir { meta.is_dir() } else { meta.is_file() }).then_some(meta));
        }
        if !meta.is_dir() {
            return Ok(None);
        }
    }
    Ok(None)
}

/// 打开普通文件并复核实例边界与文件身份。
pub(super) fn open_instance_file(root: &Path, relative: &Path) -> io::Result<Option<File>> {
    let Some(_before) = instance_metadata(root, relative, false)? else {
        return Ok(None);
    };
    let path = root.join(relative);
    let mut options = File::options();
    options.read(true);
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(read_flags());
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x00200000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    let file = match options.open(&path) {
        Ok(file) => file,
        Err(error)
            if error.kind() == io::ErrorKind::NotFound
                || instance_metadata(root, relative, false)?.is_none() =>
        {
            return Ok(None)
        }
        Err(error) => return Err(error),
    };
    let after = file.metadata()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if (_before.dev(), _before.ino()) != (after.dev(), after.ino()) {
            return Ok(None);
        }
    }
    if !after.is_file() || is_link(&after) || instance_metadata(root, relative, false)?.is_none() {
        return Ok(None);
    }
    match path.canonicalize() {
        Ok(real) if real == path => Ok(Some(file)),
        Ok(_) => Ok(None),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn recent_files(
    root: &Path,
    dirs: &[&str],
    limit: usize,
    filter: impl Fn(&str) -> bool,
    matches_run: impl Fn(&Path, &Metadata) -> bool,
) -> io::Result<Vec<PathBuf>> {
    let mut latest = Vec::new();
    for dir in dirs {
        let dir = Path::new(dir);
        if !dir.as_os_str().is_empty() && instance_metadata(root, dir, true)?.is_none() {
            continue;
        }
        let entries = match fs::read_dir(root.join(dir)) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            result => result?,
        };
        for entry in entries {
            let relative = dir.join(entry?.file_name());
            if !relative
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(&filter)
            {
                continue;
            }
            let Some(meta) = instance_metadata(root, &relative, false)? else {
                continue;
            };
            if !matches_run(&relative, &meta) {
                continue;
            }
            latest.push((meta.modified().unwrap_or(SystemTime::UNIX_EPOCH), relative));
            latest.sort_unstable();
            if latest.len() > limit {
                latest.remove(0);
            }
        }
    }
    Ok(latest.into_iter().rev().map(|(_, path)| path).collect())
}

const MTIME_SLACK: Duration = Duration::from_secs(2);

#[derive(Clone, Copy)]
struct RunWindow {
    earliest: SystemTime,
    latest: Option<SystemTime>,
    pid: Option<u32>,
}

impl RunWindow {
    fn for_run(run: &ActiveRunRecord) -> Option<Self> {
        Some(Self {
            earliest: unix_time(run.started_at)?.checked_sub(MTIME_SLACK)?,
            latest: if run.state == RunState::Exited {
                unix_time(run.updated_at).and_then(|time| time.checked_add(MTIME_SLACK))
            } else {
                None
            },
            pid: run.pid,
        })
    }

    fn from_game_log(meta: &Metadata) -> Option<Self> {
        // 创建时间比写入时间更接近游戏启动，日志不断追加时仍保留正常的崩溃报告。
        let modified = meta.modified().ok()?;
        let start = meta.created().unwrap_or(modified).min(modified);
        Some(Self {
            earliest: start.checked_sub(MTIME_SLACK)?,
            latest: Some(modified),
            pid: None,
        })
    }

    fn matches(&self, path: &Path, meta: &Metadata, native: bool) -> bool {
        meta.modified().is_ok_and(|time| {
            time >= self.earliest && self.latest.is_none_or(|latest| time <= latest)
        }) && (!native
            || self.pid.is_none_or(|pid| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .and_then(|name| name.strip_prefix("hs_err_pid"))
                    .and_then(|name| name.strip_suffix(".log"))
                    .and_then(|number| number.parse::<u32>().ok())
                    == Some(pid)
            }))
    }
}

fn unix_time(timestamp: i64) -> Option<SystemTime> {
    SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(timestamp.try_into().ok()?))
}

/// 收集当前运行的证据或导出附件，历史日志仅在无从关联且允许导出时附带。
pub(super) fn sources(
    root: &Path,
    run_id: Option<&str>,
    run: Option<&ActiveRunRecord>,
    reports: usize,
    native: usize,
) -> DmcResult<Vec<Source>> {
    let game_log = run_id
        .map(|id| {
            validate_id(id)
                .map_err(|_| DmcError::invalid_params("Invalid crash evidence run_id"))?;
            Ok::<_, DmcError>(Path::new(".dmc/game_logs").join(format!("{id}.log")))
        })
        .transpose()?;
    let mut window = run
        .filter(|run| Some(run.run_id.as_str()) == run_id)
        .and_then(RunWindow::for_run);
    if window.as_ref().is_none_or(|window| window.latest.is_none()) {
        if let Some(path) = &game_log {
            let log_window = instance_metadata(root, path, false)?
                .as_ref()
                .and_then(RunWindow::from_game_log);
            window = match (window, log_window) {
                (Some(mut run), Some(log)) => {
                    run.latest = log.latest;
                    Some(run)
                }
                (_, log) => log,
            };
        }
    }

    let mut sources = Vec::new();
    if run_id.is_none() || window.is_some() {
        for (dirs, count, native) in [
            (&["crash-reports"][..], reports, false),
            (&["", "logs"][..], native, true),
        ] {
            let paths = recent_files(
                root,
                dirs,
                count,
                |name| {
                    if native {
                        name.starts_with("hs_err_pid") && name.ends_with(".log")
                    } else {
                        name.ends_with(".txt")
                    }
                },
                |path, meta| {
                    window
                        .as_ref()
                        .is_none_or(|window| window.matches(path, meta, native))
                },
            )?;
            sources.extend(paths.into_iter().map(|path| Source {
                path,
                tail: false,
                native,
                window,
            }));
        }
        let path = PathBuf::from("logs/latest.log");
        if window.is_none()
            || instance_metadata(root, &path, false)?.is_some_and(|meta| {
                window
                    .as_ref()
                    .is_some_and(|window| window.matches(&path, &meta, false))
            })
        {
            sources.push(Source {
                path,
                tail: true,
                native: false,
                window,
            });
        }
    }
    if let Some(path) = game_log {
        sources.push(Source {
            path,
            tail: true,
            native: false,
            window: None,
        });
    }
    Ok(sources)
}

/// 校验根目录并生成规范路径。
pub(super) fn instance_root(path: &Path) -> DmcResult<PathBuf> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_dir() || is_link(&metadata) {
        return Err(DmcError::sandbox_violation("Invalid crash evidence root"));
    }
    Ok(path.canonicalize()?)
}

/// 识别软链和 Windows 重解析点。
fn is_link(metadata: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    metadata.file_type().is_symlink()
}

/// 设置 macOS 的不跟随软链和非阻塞标记。
#[cfg(target_os = "macos")]
const fn read_flags() -> i32 {
    0x100 | 4
}

/// 设置各 Linux 架构的不跟随软链和非阻塞标记。
#[cfg(target_os = "linux")]
const fn read_flags() -> i32 {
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
}
