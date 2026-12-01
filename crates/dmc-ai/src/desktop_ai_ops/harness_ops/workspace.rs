//! 按确定顺序收集工作区文件引用，跳过存档、缓存与符号链接。

use std::ffi::OsString;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use dmc_core::storage::validate_id;
use dmc_core::DmcResult;
use serde_json::{json, Value};

use crate::desktop_bridge::DesktopBridge;
use crate::desktop_schema::AiWorkspaceFilesParams;
use crate::diary::SessionScope;

const MAX_WORKSPACE_FILES: usize = 200;
const MAX_SCAN_DEPTH: usize = 4;

/// 列出实例沙盒内可供 `@` 引用的安全相对文件路径（跳过 `saves/` 与大资源/缓存目录）。
pub(in crate::desktop_ai_ops) async fn workspace_files(
    bridge: &DesktopBridge,
    p: AiWorkspaceFilesParams,
) -> DmcResult<Value> {
    let SessionScope::Instance { instance_id } = p.scope else {
        return Ok(json!({ "files": [] }));
    };
    validate_id(&instance_id)?;
    let limit = p.limit.unwrap_or(80).clamp(1, MAX_WORKSPACE_FILES);
    let needle = p
        .query
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let core = Arc::clone(&bridge.core);
    let files = crate::blocking::run(move || {
        let mut dir_buf = core.instance_dir(&instance_id)?;
        let mut rel_buf = String::with_capacity(64);
        let mut out = Vec::with_capacity(limit);
        collect_files(
            &mut dir_buf,
            &mut rel_buf,
            0,
            needle.as_deref(),
            limit,
            &mut out,
        );
        out.sort_unstable();
        Ok(out)
    })
    .await?;
    Ok(json!({ "files": files }))
}

fn contains_ignore_ascii_case(haystack: &str, needle_lower: &str) -> bool {
    let h = haystack.as_bytes();
    let n = needle_lower.as_bytes();
    if n.is_empty() {
        return true;
    }
    if n.len() > h.len() {
        return false;
    }
    let first = n[0];
    let limit = h.len() - n.len();
    for i in 0..=limit {
        if h[i].to_ascii_lowercase() == first && h[i + 1..i + n.len()].eq_ignore_ascii_case(&n[1..])
        {
            return true;
        }
    }
    false
}

fn is_skipped_dir(rel: &str, name: &str) -> bool {
    matches!(
        rel,
        "saves"
            | "libraries"
            | "assets"
            | "versions"
            | "natives"
            | ".dmc/sessions"
            | ".dmc/game_logs"
            | ".dmc/snapshots"
            | ".dmc/cache"
            | ".fabric"
            | ".quilt"
            | ".mixin.out"
    ) || matches!(name, ".git" | "node_modules" | ".cache" | "cache")
}

fn collect_files(
    dir_buf: &mut PathBuf,
    rel_buf: &mut String,
    depth: usize,
    needle: Option<&str>,
    limit: usize,
    out: &mut Vec<String>,
) {
    if depth > MAX_SCAN_DEPTH || out.len() >= limit {
        return;
    }
    let Ok(entries) = fs::read_dir(&*dir_buf) else {
        return;
    };
    let mut items: Vec<(OsString, bool)> = entries
        .flatten()
        .filter_map(|entry| {
            let ft = entry.file_type().ok()?;
            if ft.is_symlink() || (!ft.is_dir() && !ft.is_file()) {
                return None;
            }
            Some((entry.file_name(), ft.is_dir()))
        })
        .collect();
    items.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    let base_len = rel_buf.len();
    for (raw_name, is_dir) in items {
        if out.len() >= limit {
            break;
        }
        let name = raw_name.to_string_lossy();
        if base_len > 0 {
            rel_buf.push('/');
        }
        rel_buf.push_str(&name);
        if is_dir {
            if !is_skipped_dir(rel_buf, &name) {
                dir_buf.push(&raw_name);
                collect_files(dir_buf, rel_buf, depth + 1, needle, limit, out);
                dir_buf.pop();
            }
        } else if needle.is_none_or(|q| contains_ignore_ascii_case(rel_buf, q)) {
            out.push(rel_buf.clone());
        }
        rel_buf.truncate(base_len);
    }
}
