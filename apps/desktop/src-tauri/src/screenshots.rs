//! 严格限定在实例 `screenshots/` 沙盒目录内的截图列表与安全预览读取命令。

use std::fs;
use std::path::Path;
use std::time::UNIX_EPOCH;

use dmc_core::{mc::InstanceSubdirKind, security::RedactionExit};
use serde::Serialize;
use tauri::State;

use crate::DesktopState;

const MAX_SCREENSHOTS: usize = 200;
const MAX_IMAGE_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Debug, Clone, Serialize)]
pub(crate) struct ScreenshotEntry {
    pub file_name: String,
    pub rel_path: String,
    pub size_bytes: u64,
    pub modified_at: Option<u64>,
}

fn mime_for_extension(name: &str) -> Option<&'static str> {
    let ext = Path::new(name).extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "webp" => Some("image/webp"),
        _ => None,
    }
}

pub(crate) fn validate_screenshot_name(raw: &str) -> Result<(&str, &'static str), &'static str> {
    let name = raw.trim();
    if name.is_empty()
        || name.len() > 255
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || name.chars().any(|c| c.is_control())
    {
        return Err("截图文件名无效。");
    }
    let mime = mime_for_extension(name).ok_or("仅支持读取 PNG / JPEG / WebP 截图文件。")?;
    Ok((name, mime))
}

fn encode_base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((triple >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(triple & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}

pub(crate) fn list_screenshots_in_dir(dir: &Path) -> Result<Vec<ScreenshotEntry>, String> {
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut entries = Vec::new();
    let read_dir = fs::read_dir(dir).map_err(|_| "无法读取截图目录。")?;
    for entry in read_dir.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_file() || file_type.is_symlink() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if mime_for_extension(&name).is_none() {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let modified_at = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs());
        entries.push(ScreenshotEntry {
            rel_path: format!("screenshots/{name}"),
            file_name: name,
            size_bytes: meta.len(),
            modified_at,
        });
    }
    entries.sort_by(|a, b| {
        b.modified_at
            .cmp(&a.modified_at)
            .then_with(|| b.file_name.cmp(&a.file_name))
    });
    entries.truncate(MAX_SCREENSHOTS);
    Ok(entries)
}

pub(crate) fn read_screenshot_in_dir(dir: &Path, file_name: &str) -> Result<String, String> {
    let (name, mime) = validate_screenshot_name(file_name).map_err(str::to_owned)?;
    let canon_dir = fs::canonicalize(dir).map_err(|_| "截图目录不存在。")?;
    let candidate = canon_dir.join(name);
    let meta = fs::symlink_metadata(&candidate).map_err(|_| "截图文件不存在。")?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err("拒绝读取符号链接或非普通文件。".into());
    }
    if meta.len() > MAX_IMAGE_BYTES {
        return Err("截图文件超过 16 MiB 预览上限。".into());
    }
    let canon_file = fs::canonicalize(&candidate).map_err(|_| "无法解析截图文件路径。")?;
    if canon_file.parent() != Some(canon_dir.as_path()) {
        return Err("截图路径越界。".into());
    }
    let bytes = fs::read(&canon_file).map_err(|_| "读取截图文件失败。")?;
    Ok(format!("data:{mime};base64,{}", encode_base64(&bytes)))
}

#[tauri::command]
pub(crate) async fn dmc_list_screenshots(
    state: State<'_, DesktopState>,
    instance_id: String,
) -> Result<Vec<ScreenshotEntry>, String> {
    let redactor = state.bridge.core().redactor().clone();
    let dir = state
        .bridge
        .resolve_instance_subdir_host(&instance_id, InstanceSubdirKind::Screenshots)
        .map_err(|e| redactor.redact_for_exit(RedactionExit::ToolResult, &e.message))?;
    tokio::task::spawn_blocking(move || list_screenshots_in_dir(&dir))
        .await
        .map_err(|_| "读取截图任务失败。".to_owned())?
}

#[tauri::command]
pub(crate) async fn dmc_read_screenshot(
    state: State<'_, DesktopState>,
    instance_id: String,
    file_name: String,
) -> Result<String, String> {
    let redactor = state.bridge.core().redactor().clone();
    let dir = state
        .bridge
        .resolve_instance_subdir_host(&instance_id, InstanceSubdirKind::Screenshots)
        .map_err(|e| redactor.redact_for_exit(RedactionExit::ToolResult, &e.message))?;
    tokio::task::spawn_blocking(move || read_screenshot_in_dir(&dir, &file_name))
        .await
        .map_err(|_| "读取截图预览任务失败。".to_owned())?
}
