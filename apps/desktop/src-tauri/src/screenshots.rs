//! 严格从已校验 `<DataRoot>` 起逐段无跟随打开 `instances/<id>/screenshots` 沙盒目录的截图列表与预览读取命令（P0-12 & P0-R1）。

use std::io::Read;
use std::path::Path;
use std::time::UNIX_EPOCH;

use base64::Engine as _;
use dmc_core::{mc::InstanceSubdirKind, security::RedactionExit};
use serde::Serialize;
use tauri::State;

use crate::fs_nofollow::{
    is_symlink_or_reparse, open_bound_dir_under_root, open_bound_file_under_root,
    validate_single_segment, BoundDirChain, BoundOpenErr,
};
use crate::DesktopState;

const MAX_SCREENSHOTS: usize = 200;
pub(crate) const MAX_IMAGE_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Debug, Clone, Serialize)]
pub(crate) struct ScreenshotEntry {
    pub file_name: String,
    pub rel_path: String,
    pub size_bytes: u64,
    pub modified_at: Option<u64>,
}

fn mime_for_extension(name: &str) -> Option<&'static str> {
    let ext = Path::new(name).extension()?.to_str()?;
    if ext.eq_ignore_ascii_case("png") {
        Some("image/png")
    } else if ext.eq_ignore_ascii_case("jpg") || ext.eq_ignore_ascii_case("jpeg") {
        Some("image/jpeg")
    } else if ext.eq_ignore_ascii_case("webp") {
        Some("image/webp")
    } else {
        None
    }
}

pub(crate) fn validate_screenshot_name(raw: &str) -> Result<(&str, &'static str), &'static str> {
    let name = validate_single_segment(raw.trim()).map_err(|_| "截图文件名无效。")?;
    let mime = mime_for_extension(name).ok_or("仅支持读取 PNG / JPEG / WebP 截图文件。")?;
    Ok((name, mime))
}

#[cfg(test)]
pub(crate) fn list_screenshots_in_dir(dir: &Path) -> Result<Vec<ScreenshotEntry>, String> {
    match open_bound_dir_under_root(dir, &[]) {
        Ok(bound) => list_bound_screenshots(&bound),
        Err(BoundOpenErr::NotFound) => Ok(Vec::new()),
        Err(err) => Err(err.into_string()),
    }
}

fn list_bound_screenshots(dir: &BoundDirChain) -> Result<Vec<ScreenshotEntry>, String> {
    let mut entries = Vec::new();
    dir.visit_names(|name| {
        if mime_for_extension(name).is_none() {
            return;
        }
        let Ok(meta) = dir.entry_metadata(name) else {
            return;
        };
        if !meta.is_file() || is_symlink_or_reparse(&meta) {
            return;
        }
        let modified_at = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs());
        entries.push(ScreenshotEntry {
            rel_path: format!("screenshots/{name}"),
            file_name: name.to_owned(),
            size_bytes: meta.len(),
            modified_at,
        });
    })
    .map_err(|_| "无法读取截图目录。")?;
    let cmp = |a: &ScreenshotEntry, b: &ScreenshotEntry| {
        b.modified_at
            .cmp(&a.modified_at)
            .then_with(|| b.file_name.cmp(&a.file_name))
    };
    if entries.len() > MAX_SCREENSHOTS {
        entries.select_nth_unstable_by(MAX_SCREENSHOTS, cmp);
        entries.truncate(MAX_SCREENSHOTS);
    }
    entries.sort_unstable_by(cmp);
    Ok(entries)
}

pub(crate) fn read_screenshot_under_root(
    trusted_root: &Path,
    rel_segments: &[&str],
    file_name: &str,
) -> Result<String, String> {
    let (name, mime) = validate_screenshot_name(file_name).map_err(str::to_owned)?;
    let (file, initial_len) = open_bound_file_under_root(trusted_root, rel_segments, name)?;
    if initial_len > MAX_IMAGE_BYTES {
        return Err("截图文件超过 16 MiB 预览上限。".into());
    }
    // 预留 +1 字节供 `read_to_end` 探测 EOF，避免满容时触发 2× 扩容。
    let cap = usize::try_from(initial_len.min(MAX_IMAGE_BYTES))
        .unwrap_or(0)
        .saturating_add(1);
    let mut bytes = Vec::with_capacity(cap);
    file.take(MAX_IMAGE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "读取截图文件失败。")?;
    if (bytes.len() as u64) > MAX_IMAGE_BYTES {
        return Err("截图文件超过 16 MiB 预览上限。".into());
    }
    let encoded_len =
        base64::encoded_len(bytes.len(), true).ok_or_else(|| "截图编码长度溢出。".to_owned())?;
    let prefix_len = "data:".len() + mime.len() + ";base64,".len();
    let mut out = String::with_capacity(prefix_len.saturating_add(encoded_len));
    out.push_str("data:");
    out.push_str(mime);
    out.push_str(";base64,");
    base64::engine::general_purpose::STANDARD.encode_string(&bytes, &mut out);
    Ok(out)
}

/// 相对已验证目录句柄单次打开普通截图文件，并在同一文件句柄上最多读取 `MAX_IMAGE_BYTES + 1` 字节（P0-12）。
#[cfg(test)]
pub(crate) fn read_screenshot_in_dir(dir: &Path, file_name: &str) -> Result<String, String> {
    read_screenshot_under_root(dir, &[], file_name)
}

#[tauri::command]
pub(crate) async fn dmc_list_screenshots(
    state: State<'_, DesktopState>,
    instance_id: String,
) -> Result<Vec<ScreenshotEntry>, String> {
    let bridge = state.bridge.clone();
    let redactor = state.bridge.core().redactor().clone();
    tokio::task::spawn_blocking(move || {
        let _ = bridge
            .resolve_instance_subdir_host(&instance_id, InstanceSubdirKind::Screenshots)
            .map_err(|e| redactor.redact_for_exit(RedactionExit::ToolResult, &e.message))?;
        let data_root = bridge
            .core()
            .paths()
            .map(|p| p.data_root.clone())
            .map_err(|e| redactor.redact_for_exit(RedactionExit::ToolResult, &e.message))?;
        let inst = instance_id.trim();
        let _inst_chain =
            open_bound_dir_under_root(&data_root, &["instances", inst]).map_err(|e| match e {
                BoundOpenErr::NotFound => "实例目录不存在。".to_owned(),
                BoundOpenErr::Invalid(msg) => msg.to_owned(),
            })?;
        let shots_chain =
            match open_bound_dir_under_root(&data_root, &["instances", inst, "screenshots"]) {
                Ok(chain) => chain,
                Err(BoundOpenErr::NotFound) => return Ok(Vec::new()),
                Err(BoundOpenErr::Invalid(msg)) => return Err(msg.to_owned()),
            };
        list_bound_screenshots(&shots_chain)
    })
    .await
    .map_err(|_| "读取截图任务失败。".to_owned())?
}

#[tauri::command]
pub(crate) async fn dmc_read_screenshot(
    state: State<'_, DesktopState>,
    instance_id: String,
    file_name: String,
) -> Result<String, String> {
    let bridge = state.bridge.clone();
    let redactor = state.bridge.core().redactor().clone();
    tokio::task::spawn_blocking(move || {
        let _ = bridge
            .resolve_instance_subdir_host(&instance_id, InstanceSubdirKind::Screenshots)
            .map_err(|e| redactor.redact_for_exit(RedactionExit::ToolResult, &e.message))?;
        let data_root = bridge
            .core()
            .paths()
            .map(|p| p.data_root.clone())
            .map_err(|e| redactor.redact_for_exit(RedactionExit::ToolResult, &e.message))?;
        read_screenshot_under_root(
            &data_root,
            &["instances", instance_id.trim(), "screenshots"],
            &file_name,
        )
    })
    .await
    .map_err(|_| "读取截图预览任务失败。".to_owned())?
}

#[cfg(test)]
#[path = "screenshots_tests.rs"]
mod tests;
