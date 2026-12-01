//! 为命令导出的崩溃包附加最新启动器日志，在同盘暂存目录中完成二次脱敏后再发布。

use std::{
    fs::{self, File},
    io,
    path::{Path, PathBuf},
};

use uuid::Uuid;
use zip::ZipWriter;

use super::{
    bundle::{entry, zip_error, EXPORT_LIMIT, ZIP_EXIT},
    log_text::write_redacted_lines,
    sources::{instance_metadata, open_instance_file, recent_files},
    CrashBundleExportResult,
};
use crate::{security::Redactor, AppCore, DmcError, DmcResult};

fn newest_log(dir: &Path) -> DmcResult<Option<File>> {
    let Some(parent) = dir.parent() else {
        return Ok(None);
    };
    let Some(name) = dir.file_name().and_then(|s| s.to_str()) else {
        return Ok(None);
    };
    let parent = match parent.canonicalize() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        result => result?,
    };
    if instance_metadata(&parent, Path::new(name), true)?.is_none() {
        return Ok(None);
    }
    let recent = recent_files(
        &parent,
        &[name],
        1,
        |name| name.starts_with("launcher-") && name.ends_with(".log"),
        |_, _| true,
    )?;
    match recent.first() {
        Some(path) => Ok(open_instance_file(&parent, path)?),
        None => Ok(None),
    }
}

struct StagingDir(PathBuf);

impl StagingDir {
    fn new(output: &Path) -> DmcResult<Self> {
        let dir = output.with_file_name(format!(".crash-{}", Uuid::new_v4()));
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for StagingDir {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.0.join("bundle.zip"));
        let _ = fs::remove_dir(&self.0);
    }
}

fn publish(
    staging: StagingDir,
    output: PathBuf,
    log: File,
    redactor: &Redactor,
    count: usize,
) -> DmcResult<CrashBundleExportResult> {
    let staged = staging.0.join("bundle.zip");
    let file = File::options().read(true).write(true).open(&staged)?;
    let mut zip = ZipWriter::new_append(file).map_err(zip_error)?;
    entry(&mut zip, "crash_and_logs/launcher.log")?;
    write_redacted_lines(log, &mut zip, EXPORT_LIMIT, true, redactor, ZIP_EXIT)?;
    zip.finish().map_err(zip_error)?.sync_all()?;
    fs::rename(staged, &output)?;
    Ok(CrashBundleExportResult {
        output_zip_path: output,
        file_count: count + 1,
    })
}

/// 保留 AppCore 既有构造入口，由受信任的命令宿主提供本次导出的日志目录。
pub(crate) async fn export_with_launcher_log(
    core: &AppCore,
    instance_id: &str,
    run_id: Option<String>,
    exit_code: Option<i32>,
    output: PathBuf,
    launcher_logs_dir: Option<PathBuf>,
) -> DmcResult<CrashBundleExportResult> {
    let log = tokio::task::spawn_blocking(move || {
        launcher_logs_dir
            .as_deref()
            .map(newest_log)
            .transpose()
            .map(Option::flatten)
    })
    .await
    .map_err(|_| DmcError::internal("读取启动器日志失败。"))??;
    let Some(log) = log else {
        return core
            .export_instance_crash_bundle(instance_id, run_id, exit_code, &output)
            .await;
    };
    let core = core.clone();
    let id = instance_id.to_owned();
    // 调用方断开也要等已有的阻塞写入结束，再释放私有暂存目录。
    tokio::spawn(async move {
        let staging = StagingDir::new(&output)?;
        let base = core
            .export_instance_crash_bundle(&id, run_id, exit_code, &staging.0.join("bundle.zip"))
            .await?;
        tokio::task::spawn_blocking(move || {
            publish(staging, output, log, core.redactor(), base.file_count)
        })
        .await
        .map_err(|_| DmcError::internal("发布崩溃包失败。"))?
    })
    .await
    .map_err(|_| DmcError::internal("导出崩溃包失败。"))?
}

#[cfg(test)]
#[path = "launcher_log_tests.rs"]
mod tests;
