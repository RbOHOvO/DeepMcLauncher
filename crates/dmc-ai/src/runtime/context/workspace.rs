//! Describe the instance workspace using bounded samples from sandbox-validated paths.

use dmc_core::security::resolve_in_sandbox;
use dmc_core::SandboxAccessMode;
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

const MAX_LIST_ITEMS: usize = 20;
const MAX_CONFIG_SAMPLES: usize = 30;

pub(super) fn overview(root: &Path, canonical_root: &Path) -> Value {
    let path = |rel| safe_subpath(root, canonical_root, rel);
    let saves = list_child_names(path("saves").as_deref(), true, MAX_LIST_ITEMS);
    let resourcepacks = list_child_names(path("resourcepacks").as_deref(), false, MAX_LIST_ITEMS);
    let shaderpacks = list_child_names(path("shaderpacks").as_deref(), false, MAX_LIST_ITEMS);
    let config_files = list_child_names(path("config").as_deref(), false, MAX_CONFIG_SAMPLES);
    let recent_crashes = list_recent_files(path("crash-reports").as_deref(), 5);
    let recent_run_logs = list_recent_files(path(".dmc/game_logs").as_deref(), 3);
    let snapshots_count = count_entries(path(".dmc/snapshots").as_deref());
    let latest_log = file_meta(path("logs/latest.log").as_deref());

    json!({
        "saves": saves,
        "resourcepacks": resourcepacks,
        "shaderpacks": shaderpacks,
        "config_files": config_files,
        "latest_log": latest_log,
        "recent_crashes": recent_crashes,
        "recent_run_logs": recent_run_logs,
        "snapshots_count": snapshots_count,
    })
}

pub(super) fn safe_subpath(root: &Path, canonical_root: &Path, rel: &str) -> Option<PathBuf> {
    let resolved = resolve_in_sandbox(root, rel, SandboxAccessMode::CoreInternal).ok()?;
    (resolved == canonical_root.join(rel)).then_some(resolved)
}

fn list_child_names(dir: Option<&Path>, dirs_only: bool, limit: usize) -> Value {
    let Some(dir) = dir else {
        return json!({ "count": 0, "names": [] });
    };
    let Ok(entries) = fs::read_dir(dir) else {
        return json!({ "count": 0, "names": [] });
    };
    let mut names = Vec::new();
    for entry in entries.flatten() {
        let raw = entry.file_name();
        let lossy = raw.to_string_lossy();
        if lossy.starts_with('.') {
            continue;
        }
        let Ok(ft) = entry.file_type() else { continue };
        if ft.is_symlink() || (dirs_only && !ft.is_dir()) {
            continue;
        }
        names.push(lossy.into_owned());
    }
    let count = names.len();
    if count > limit {
        names.select_nth_unstable(limit);
        names.truncate(limit);
    }
    names.sort_unstable();
    json!({ "count": count, "names": names })
}

fn list_recent_files(dir: Option<&Path>, limit: usize) -> Vec<String> {
    let Some(dir) = dir else {
        return Vec::new();
    };
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<(u64, String)> = entries
        .flatten()
        .filter_map(|entry| {
            let raw = entry.file_name();
            let lossy = raw.to_string_lossy();
            if lossy.starts_with('.') {
                return None;
            }
            // 先用 `file_type()` 跳过目录和软链，再走 `entry.metadata()` 省去路径分配与 Windows 额外 stat。
            let ft = entry.file_type().ok()?;
            if !ft.is_file() {
                return None;
            }
            let meta = entry.metadata().ok()?;
            if !meta.is_file() {
                return None;
            }
            let modified = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs());
            Some((modified, lossy.into_owned()))
        })
        .collect();
    let cmp = |a: &(u64, String), b: &(u64, String)| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1));
    if files.len() > limit {
        files.select_nth_unstable_by(limit, cmp);
        files.truncate(limit);
    }
    files.sort_unstable_by(cmp);
    files.into_iter().map(|(_, name)| name).collect()
}

fn count_entries(dir: Option<&Path>) -> usize {
    dir.and_then(|d| fs::read_dir(d).ok()).map_or(0, |it| {
        it.flatten()
            .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
            .count()
    })
}

fn file_meta(path: Option<&Path>) -> Value {
    match path.and_then(|p| fs::symlink_metadata(p).ok()) {
        Some(meta) if meta.is_file() => json!({
            "exists": true,
            "size_bytes": meta.len(),
        }),
        _ => json!({ "exists": false }),
    }
}
