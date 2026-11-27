//! 防 Zip Slip 与防解压炸弹的整合包覆盖目录安全解包器。

use std::fs::{self, File};
use std::io::{self, BufReader, Read, Seek, Write};
use std::path::Path;

use zip::ZipArchive;

use crate::error::{DmcError, DmcResult};

const MAX_EXTRACT_FILES: usize = 20_000;
const MAX_SINGLE_FILE_BYTES: u64 = 512 * 1024 * 1024;
const MAX_TOTAL_EXTRACT_BYTES: u64 = 4 * 1024 * 1024 * 1024;

/// 严格校验整合包内的目标相对路径（拒绝越界、绝对路径、控制字符以及 `.dmc` / `instance.toml`）。
pub fn validate_pack_rel_path(raw: &str) -> DmcResult<String> {
    let normalized = raw.trim().replace('\\', "/");
    let stripped = normalized.trim_start_matches("./");
    if stripped.is_empty()
        || stripped.starts_with('/')
        || stripped.ends_with('/')
        || stripped.contains('\0')
        || stripped.chars().any(char::is_control)
    {
        return Err(DmcError::sandbox_violation(format!(
            "整合包包含非法路径：{raw}"
        )));
    }
    let mut clean_segments = Vec::new();
    for seg in stripped.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." || seg.contains(':') {
            return Err(DmcError::sandbox_violation(format!(
                "整合包路径试图越界：{raw}"
            )));
        }
        clean_segments.push(seg);
    }
    let first_lower = clean_segments[0].to_ascii_lowercase();
    if first_lower == ".dmc" || first_lower == "instance.toml" {
        return Err(DmcError::sandbox_violation(format!(
            "整合包不允许覆写受保护文件：{raw}"
        )));
    }
    Ok(clean_segments.join("/"))
}

/// 统计指定覆盖目录前缀下的普通文件条数（供导入前预检展示）。
pub(super) fn count_override_entries<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    prefixes: &[String],
) -> usize {
    if prefixes.is_empty() {
        return 0;
    }
    let mut count = 0usize;
    for idx in 0..archive.len() {
        let Ok(entry) = archive.by_index(idx) else {
            continue;
        };
        if entry.is_dir() || is_zip_symlink(&entry) {
            continue;
        }
        let norm = entry.name().replace('\\', "/");
        for prefix in prefixes {
            if let Some(rest) = norm.strip_prefix(prefix) {
                if !rest.is_empty() && validate_pack_rel_path(rest).is_ok() {
                    count += 1;
                    break;
                }
            }
        }
    }
    count
}

/// 按前缀先后顺序将覆盖目录安全解压至新建实例根目录（`client-overrides` 自动覆盖 `overrides`）。
pub fn extract_modpack_overrides(
    archive_path: &Path,
    override_prefixes: &[String],
    instance_root: &Path,
) -> DmcResult<usize> {
    if override_prefixes.is_empty() {
        return Ok(0);
    }
    let file = File::open(archive_path)?;
    let mut archive = ZipArchive::new(BufReader::new(file))
        .map_err(|_| DmcError::invalid_params("整合包压缩归档损坏。"))?;
    let mut extracted = 0usize;
    let mut total_bytes = 0u64;

    // 按前缀顺序分层解包，保证靠后的覆盖目录（如 client-overrides/）优先生效。
    for prefix in override_prefixes {
        for idx in 0..archive.len() {
            let mut entry = archive
                .by_index(idx)
                .map_err(|e| DmcError::invalid_params(format!("读取压缩包条目失败：{e}")))?;
            if entry.is_dir() || is_zip_symlink(&entry) {
                continue;
            }
            let norm = entry.name().replace('\\', "/");
            let Some(rest) = norm.strip_prefix(prefix) else {
                continue;
            };
            if rest.is_empty() {
                continue;
            }
            let rel = validate_pack_rel_path(rest)?;
            extracted += 1;
            if extracted > MAX_EXTRACT_FILES {
                return Err(DmcError::invalid_params(
                    "整合包覆盖文件数量超过 20,000 上限。",
                ));
            }
            if entry.size() > MAX_SINGLE_FILE_BYTES {
                return Err(DmcError::invalid_params(format!(
                    "整合包文件 {rel} 体积超过 512 MiB 上限。"
                )));
            }
            let dest = instance_root.join(&rel);
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent)?;
            }
            // 解压前确认目标及父级非符号链接，防止目录内软链重定向。
            ensure_no_symlink_between(instance_root, &dest)?;
            let mut out = File::create(&dest)?;
            let mut buf = [0u8; 32 * 1024];
            let mut written_file = 0u64;
            loop {
                let n = entry.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                written_file += n as u64;
                total_bytes += n as u64;
                if written_file > MAX_SINGLE_FILE_BYTES || total_bytes > MAX_TOTAL_EXTRACT_BYTES {
                    drop(out);
                    let _ = fs::remove_file(&dest);
                    return Err(DmcError::invalid_params(
                        "整合包解压体积超过安全上限，已中止。",
                    ));
                }
                out.write_all(&buf[..n])?;
            }
            out.flush()?;
        }
    }
    Ok(extracted)
}

fn is_zip_symlink<R: Read>(entry: &zip::read::ZipFile<'_, R>) -> bool {
    entry
        .unix_mode()
        .is_some_and(|mode| (mode & 0o170000) == 0o120000)
}

fn ensure_no_symlink_between(root: &Path, target: &Path) -> DmcResult<()> {
    let rel = target
        .strip_prefix(root)
        .map_err(|_| DmcError::sandbox_violation("解压路径脱离实例根目录。"))?;
    let mut cur = root.to_path_buf();
    for comp in rel.components() {
        cur.push(comp);
        match fs::symlink_metadata(&cur) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(DmcError::sandbox_violation(
                    "检测到符号链接，拒绝解压写入。",
                ));
            }
            Ok(_) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => break,
            Err(err) => return Err(err.into()),
        }
    }
    Ok(())
}
