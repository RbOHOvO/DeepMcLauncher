//! 同盘原子发布崩溃报告 ZIP，清除配置隐私字段并逐行脱敏每个文本条目。

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use toml::{Table, Value};
use uuid::Uuid;
use zip::{result::ZipError, write::SimpleFileOptions, CompressionMethod, ZipWriter};

use crate::error::{DmcError, DmcResult};
use crate::security::{RedactionExit, Redactor};

use super::log_text::{redact_lines, write_redacted_lines};
use super::sources::{instance_metadata, instance_root, open_instance_file, sources, Source};
use super::CrashAnalysisReport;
use crate::types::ActiveRunRecord;

pub(super) const EXPORT_LIMIT: u64 = 4 * 1024 * 1024;
pub(super) const ZIP_EXIT: RedactionExit = RedactionExit::CrashExport;

/// 导出离线崩溃报告的输入。
#[derive(Debug, Clone)]
pub struct CrashBundleRequest {
    /// 实例根目录。
    pub instance_root: PathBuf,
    /// 调用方指定的目标 ZIP 路径。
    pub output_zip_path: PathBuf,
    /// 用于定位本次游戏日志的运行标识。
    pub run_id: Option<String>,
    /// 已知的游戏退出码。
    pub exit_code: Option<i32>,
    /// 已有的离线分析结论。
    pub analysis: CrashAnalysisReport,
    /// 调用方提供的 Mod 清单及体检结果，缺省时读取 Mod 目录。
    pub mods_report_text: Option<String>,
}

/// 已完成的崩溃报告导出。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CrashBundleExportResult {
    /// 导出的 ZIP 路径。
    pub output_zip_path: PathBuf,
    /// 导出的文本文件数。
    pub file_count: usize,
}

/// 构建全文件脱敏 ZIP，并在写入完成后原子替换目标文件。
pub fn export_redacted_crash_bundle(
    req: &CrashBundleRequest,
    redactor: &Redactor,
) -> DmcResult<CrashBundleExportResult> {
    export_crash_bundle_for_run(req, redactor, None)
}

/// 使用已校验归属的运行记录筛选导出的日志与崩溃报告。
pub(crate) fn export_crash_bundle_for_run(
    req: &CrashBundleRequest,
    redactor: &Redactor,
    run: Option<&ActiveRunRecord>,
) -> DmcResult<CrashBundleExportResult> {
    let root = instance_root(&req.instance_root)?;
    let sources = sources(&root, req.run_id.as_deref(), run, 3, 2)?;
    if req.output_zip_path.file_name().is_none() {
        return Err(DmcError::invalid_params("Missing crash ZIP file name"));
    }
    let tmp = req
        .output_zip_path
        .with_file_name(format!(".crash-{}.tmp", Uuid::new_v4()));
    let mut options = File::options();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(&tmp)?;
    let result = (|| {
        let mut zip = ZipWriter::new(file);
        let file_count = write_bundle(&mut zip, req, &root, &sources, redactor)?;
        zip.finish().map_err(zip_error)?.sync_all()?;
        fs::rename(&tmp, &req.output_zip_path)?;
        Ok(CrashBundleExportResult {
            output_zip_path: req.output_zip_path.clone(),
            file_count,
        })
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

fn write_bundle(
    zip: &mut ZipWriter<File>,
    req: &CrashBundleRequest,
    root: &Path,
    sources: &[Source],
    redactor: &Redactor,
) -> DmcResult<usize> {
    entry(zip, "summary.txt")?;
    write_text(zip, &summary(req), redactor)?;
    zip.add_directory("crash_and_logs/", SimpleFileOptions::default())
        .map_err(zip_error)?;
    let mut used = BTreeSet::new();
    let mut file_count = 3;
    for (index, source) in sources.iter().enumerate() {
        if let Some(file) = source.open(root)? {
            let name = log_entry_name(source, index, redactor);
            let name = if used.insert(name.to_lowercase()) {
                name
            } else {
                format!("crash_and_logs/redacted/source-{index}.txt")
            };
            entry(zip, &name)?;
            write_redacted_lines(file, zip, EXPORT_LIMIT, source.tail, redactor, ZIP_EXIT)?;
            file_count += 1;
        }
    }
    entry(zip, "mods_list.txt")?;
    match &req.mods_report_text {
        Some(report) => write_text(zip, report, redactor)?,
        None => write_mods_list(zip, root, redactor)?,
    }
    entry(zip, "instance_safe.toml")?;
    write_text(zip, &safe_config(root, redactor)?, redactor)?;
    Ok(file_count)
}

pub(super) fn entry(zip: &mut ZipWriter<File>, name: &str) -> DmcResult<()> {
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    zip.start_file(name, options).map_err(zip_error)
}

pub(super) fn zip_error(error: ZipError) -> DmcError {
    match error {
        ZipError::Io(error) => error.into(),
        _ => DmcError::internal("Failed to construct crash ZIP"),
    }
}

fn log_entry_name(source: &Source, index: usize, redactor: &Redactor) -> String {
    if source.path.starts_with(".dmc/game_logs") {
        return "crash_and_logs/game_log.txt".to_owned();
    }
    if let Some(relative) = source.path.to_str() {
        let name = relative.replace(std::path::MAIN_SEPARATOR, "/");
        if !name
            .chars()
            .any(|ch| ch.is_control() || r#"\:*?"<>|"#.contains(ch))
            && redactor.redact_for_exit(ZIP_EXIT, &name) == name
        {
            return format!("crash_and_logs/{name}");
        }
    }
    format!("crash_and_logs/redacted/source-{index}.txt")
}

fn summary(req: &CrashBundleRequest) -> String {
    let exit_code = req
        .exit_code
        .or(req.analysis.exit_code)
        .map_or_else(|| "未知".to_owned(), |code| code.to_string());
    let mut text = format!(
        "操作系统与架构：{} / {}\n退出码：{exit_code}\n离线诊断：{}\n",
        std::env::consts::OS,
        std::env::consts::ARCH,
        req.analysis.summary_zh
    );
    for finding in &req.analysis.findings {
        let _ = writeln!(text, "- {}：{}", finding.title, finding.summary_zh);
    }
    for suspect in &req.analysis.suspect_mods {
        let _ = writeln!(
            text,
            "- 高度嫌疑 Mod：{}（{}，命中 {} 帧）",
            suspect.mod_id, suspect.file_name, suspect.hit_count
        );
    }
    text
}

fn write_mods_list(zip: &mut ZipWriter<File>, root: &Path, redactor: &Redactor) -> DmcResult<()> {
    let mods = Path::new("mods");
    if instance_metadata(root, mods, true)?.is_none() {
        return Ok(());
    }
    let mut files = Vec::new();
    for entry in fs::read_dir(root.join(mods))? {
        let name = entry?.file_name();
        let lower = name.to_string_lossy().to_ascii_lowercase();
        if lower.ends_with(".jar") || lower.ends_with(".jar.disabled") {
            if let Some(meta) = instance_metadata(root, &mods.join(&name), false)? {
                files.push((name, meta.len()));
            }
        }
    }
    files.sort_unstable();
    for (name, len) in files {
        write_text(
            zip,
            &format!("{}\t{len} B\n", name.to_string_lossy()),
            redactor,
        )?;
    }
    Ok(())
}

fn safe_config(root: &Path, redactor: &Redactor) -> DmcResult<String> {
    let Some(file) = open_instance_file(root, Path::new("instance.toml"))? else {
        return Ok("# 未读取到 instance.toml。\n".to_owned());
    };
    let mut bytes = Vec::new();
    file.take(EXPORT_LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() > EXPORT_LIMIT as usize {
        return Ok("# instance.toml 超过导出上限，已省略。\n".to_owned());
    }
    let Some(mut config) = std::str::from_utf8(&bytes)
        .ok()
        .and_then(|text| text.parse::<Table>().ok())
    else {
        return Ok(
            "# instance.toml failed to parse cleanly; raw content omitted for safety\n".into(),
        );
    };
    config.remove("hooks");
    if let Some(account) = config.get_mut("account") {
        if let Some(fields) = account.as_table_mut() {
            fields.remove("override_account_id");
        } else {
            config.remove("account");
        }
    }
    let config = redact_table(config, redactor);
    toml::to_string_pretty(&config)
        .map_err(|_| DmcError::internal("Failed to serialize safe instance TOML"))
}

fn redact_table(table: Table, redactor: &Redactor) -> Table {
    table
        .into_iter()
        .map(|(key, value)| {
            (
                redactor.redact_for_exit(ZIP_EXIT, &key),
                redact_value(value, redactor),
            )
        })
        .collect()
}

fn redact_value(value: Value, redactor: &Redactor) -> Value {
    match value {
        Value::String(text) => Value::String(redactor.redact_for_exit(ZIP_EXIT, &text)),
        Value::Table(table) => Value::Table(redact_table(table, redactor)),
        Value::Array(values) => Value::Array(
            values
                .into_iter()
                .map(|value| redact_value(value, redactor))
                .collect(),
        ),
        value => value,
    }
}

fn write_text(writer: &mut impl Write, text: &str, redactor: &Redactor) -> io::Result<()> {
    redact_lines(text.as_bytes(), writer, true, redactor, ZIP_EXIT)
}
