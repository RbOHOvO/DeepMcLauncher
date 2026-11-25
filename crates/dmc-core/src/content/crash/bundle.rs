//! 同盘原子发布崩溃报告 ZIP，清除配置隐私字段并逐行脱敏每个文本条目。

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::fs::{self, File, Metadata};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use toml::{Table, Value};
use uuid::Uuid;
use zip::{result::ZipError, write::SimpleFileOptions, CompressionMethod, ZipWriter};

use crate::error::{DmcError, DmcResult};
use crate::security::{RedactionExit, Redactor, MAX_STREAM_LINE_BYTES};

use super::{instance_metadata, open_instance_file, sources, CrashAnalysisReport, Source};

const EXPORT_LIMIT: u64 = 4 * 1024 * 1024;
const ZIP_EXIT: RedactionExit = RedactionExit::CrashExport;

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
    let root = instance_root(&req.instance_root)?;
    let sources = sources(&root, req.run_id.as_deref(), 3, 2)?;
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
        if let Some(file) = open_instance_file(root, &source.path)? {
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

fn entry(zip: &mut ZipWriter<File>, name: &str) -> DmcResult<()> {
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    zip.start_file(name, options).map_err(zip_error)
}

fn zip_error(error: ZipError) -> DmcError {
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
    let text = String::from_utf8_lossy(&bytes);
    let Some(mut config) = std::str::from_utf8(&bytes)
        .ok()
        .and_then(|text| text.parse::<Table>().ok())
    else {
        return Ok(config_fallback(&text));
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

fn config_fallback(text: &str) -> String {
    let mut output = String::from("# instance.toml 解析失败。以下为可辨识的原始内容。\n");
    for line in text.lines() {
        let key = line.trim_start();
        let fields = if key.starts_with('[') {
            key.parse::<Table>().ok()
        } else if let Some((key, _)) = key.split_once('=') {
            format!("{key}=0").parse::<Table>().ok()
        } else {
            Some(Table::new())
        };
        // 损坏的 TOML 无法确定表或多行值边界，从敏感或无法辨识的键起省略后续内容。
        if fields.is_none_or(|fields| {
            [
                "hooks",
                "account",
                "pre_launch",
                "post_exit",
                "override_account_id",
            ]
            .iter()
            .any(|key| fields.contains_key(*key))
        }) {
            output.push_str("# 存在敏感或无法辨识的配置段，已省略后续内容。\n");
            break;
        }
        let _ = writeln!(output, "# {line}");
    }
    output
}

fn write_text(writer: &mut impl Write, text: &str, redactor: &Redactor) -> io::Result<()> {
    redact_lines(text.as_bytes(), writer, true, redactor, ZIP_EXIT)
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
pub(super) fn is_link(metadata: &Metadata) -> bool {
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
pub(super) const fn read_flags() -> i32 {
    0x100 | 4
}

/// 设置各 Linux 架构的不跟随软链和非阻塞标记。
#[cfg(target_os = "linux")]
pub(super) const fn read_flags() -> i32 {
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

/// 根据源类型选择文件头或尾，再逐行脱敏。
pub(super) fn write_redacted_lines(
    mut file: File,
    writer: &mut impl Write,
    limit: u64,
    tail: bool,
    redactor: &Redactor,
    exit: RedactionExit,
) -> io::Result<()> {
    let size = file.metadata()?.len();
    let from_tail = tail && size > limit;
    if from_tail {
        file.seek(SeekFrom::Start(size - limit))?;
    }
    let mut reader = BufReader::new(file.take(size.min(limit)));
    if from_tail {
        reader.skip_until(b'\n')?;
    }
    redact_lines(reader, writer, size <= limit || from_tail, redactor, exit)
}

/// 脱敏并写出完整行，替换超长行并丢弃文件截断处的残行。
pub(super) fn redact_lines(
    mut reader: impl BufRead,
    writer: &mut impl Write,
    keep_last: bool,
    redactor: &Redactor,
    exit: RedactionExit,
) -> io::Result<()> {
    let mut bytes = Vec::new();
    loop {
        bytes.clear();
        if reader
            .by_ref()
            .take(MAX_STREAM_LINE_BYTES as u64 + 1)
            .read_until(b'\n', &mut bytes)?
            == 0
        {
            return Ok(());
        }
        let complete = if bytes.len() > MAX_STREAM_LINE_BYTES {
            let complete = bytes.ends_with(b"\n") || reader.skip_until(b'\n')? != 0;
            bytes.clear();
            bytes.extend_from_slice(b"<REDACTED:oversized_line>\n");
            complete
        } else {
            bytes.ends_with(b"\n")
        };
        if complete || keep_last {
            writer.write_all(
                redactor
                    .redact_for_exit(exit, &String::from_utf8_lossy(&bytes))
                    .as_bytes(),
            )?;
        }
    }
}
