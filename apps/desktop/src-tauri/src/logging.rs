//! 脱敏后同步写入 stderr 与按 UTC 日期轮换的私有启动器日志。

use std::{
    borrow::Cow,
    fs::File,
    io::{self, Write},
    path::Path,
    sync::{Arc, Mutex, RwLock},
    time::{Duration, SystemTime},
};

use dmc_core::security::{RedactionExit, Redactor};
use tracing_subscriber::{
    fmt::{format::Writer, time::FormatTime},
    EnvFilter,
};

use crate::fs_nofollow::{ensure_private_dir, open_bound_dir_under_root, BoundDirChain};

const KEEP: Duration = Duration::from_secs(7 * 24 * 60 * 60);

#[derive(Clone, Default)]
pub(crate) struct Logging {
    redactor: Arc<RwLock<Arc<Redactor>>>,
    disk: Arc<Mutex<Option<DailyLog>>>,
}

impl Logging {
    pub(crate) fn install() -> Self {
        let logging = Self::default();
        let writer = logging.clone();
        let filter = EnvFilter::try_from_default_env()
            .unwrap_or_else(|_| EnvFilter::new("dmc_desktop_lib=info,dmc_ai=warn,dmc_core=warn"));
        let _ = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_env_filter(filter)
            .with_writer(move || writer.clone())
            .try_init();
        logging
    }

    pub(crate) fn attach(&self, dir: &Path) -> io::Result<()> {
        let app_dir = dir.parent().ok_or(io::ErrorKind::InvalidInput)?;
        ensure_private_dir(app_dir)?;
        ensure_private_dir(dir)?;
        let bound = open_bound_dir_under_root(app_dir, &["logs"])
            .map_err(|_| io::ErrorKind::PermissionDenied)?;
        #[cfg(unix)]
        {
            use std::fs;
            use std::os::unix::fs::PermissionsExt;
            bound
                .dir_file
                .set_permissions(fs::Permissions::from_mode(0o700))?;
        }
        cleanup(&bound, SystemTime::now());
        let mut disk = DailyLog {
            dir: bound,
            current: None,
        };
        disk.file()?;
        *self.disk.lock().unwrap_or_else(|e| e.into_inner()) = Some(disk);
        Ok(())
    }

    pub(crate) fn use_redactor(&self, redactor: Arc<Redactor>) {
        *self.redactor.write().unwrap_or_else(|e| e.into_inner()) = redactor;
    }

    pub(crate) fn redact<'a>(&self, text: &'a str) -> Cow<'a, str> {
        self.redactor
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .redact_for_exit_cow(RedactionExit::ToolResult, text)
    }

    // tracing 的 fmt layer 每次 write_all 提交一条完整事件，跨行词典也能在双写前匹配。
    fn write_event(&self, event: &[u8], stderr: &mut impl Write) -> io::Result<()> {
        let text = String::from_utf8_lossy(event);
        let safe = self.redact(&text);
        let stderr_result = stderr.write_all(safe.as_bytes());
        if let Some(disk) = self.disk.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            disk.file()?.write_all(safe.as_bytes())?;
        }
        stderr_result
    }

    // 初始化失败即使被 RUST_LOG 过滤也必须留存。
    pub(crate) fn startup_error(&self, text: &str) {
        let _ = self.write_event(format!("ERROR {text}\n").as_bytes(), &mut io::stderr());
    }
}

impl Write for Logging {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.write_event(buf, &mut io::stderr())?;
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct DailyLog {
    dir: BoundDirChain,
    current: Option<(Option<u64>, File)>,
}

fn utc_day_index() -> Option<u64> {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .ok()
        .map(|elapsed| elapsed.as_secs() / 86_400)
}

impl DailyLog {
    fn file(&mut self) -> io::Result<&mut File> {
        let index = utc_day_index();
        if index.is_none() || self.current.as_ref().is_none_or(|(prev, _)| *prev != index) {
            let day = utc_day()?;
            let file = self.open(&day)?;
            // Do not cache a filename across a clock change while it was being opened.
            let key = index.filter(|_| utc_day_index() == index);
            self.current = Some((key, file));
        }
        Ok(&mut self.current.as_mut().expect("daily log opened").1)
    }

    fn open(&self, day: &str) -> io::Result<File> {
        self.dir.open_log(&format!("launcher-{day}.log"))
    }
}

fn utc_day() -> io::Result<String> {
    let mut iso = String::new();
    tracing_subscriber::fmt::time::time()
        .format_time(&mut Writer::new(&mut iso))
        .map_err(io::Error::other)?;
    iso.get(..10)
        .map(|date| date.replace('-', ""))
        .ok_or(io::ErrorKind::InvalidData.into())
}

fn cleanup(dir: &BoundDirChain, now: SystemTime) {
    let _ = dir.visit_names(|name| {
        if !name.starts_with("launcher-") || !name.ends_with(".log") {
            return;
        }
        let Ok(meta) = dir.entry_metadata(name) else {
            return;
        };
        if meta.is_file()
            && !crate::fs_nofollow::is_symlink_or_reparse(&meta)
            && meta
                .modified()
                .ok()
                .and_then(|t| now.duration_since(t).ok())
                .is_some_and(|age| age > KEEP)
        {
            let _ = dir.unlink_file(name);
        }
    });
}

#[cfg(test)]
#[path = "logging_tests.rs"]
mod tests;
