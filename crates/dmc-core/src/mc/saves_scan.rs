//! 存档目录遍历统计与多世界有界并行扫描。
//!
//! 遍历复用 `DirEntry::metadata()`（Unix 不跟随软链，Windows 零额外系统调用），
//! 仅在世界顶层检查 `level.dat`/`session.lock`/`icon.png`，并在多世界场景下最多使用 4 线程并行扫描。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use chrono::{DateTime, Utc};

use super::{is_directory, managed_dir, nbt, save_relative, SaveSummary};
use crate::error::{DmcError, DmcResult};
use crate::storage::paths::is_symlink_or_reparse;

struct SaveCandidate {
    name: String,
    rel_path: PathBuf,
    path: PathBuf,
    modified_at: Option<i64>,
}

struct SaveDirStats {
    size_bytes: u64,
    has_level_dat: bool,
    has_session_lock: bool,
    has_icon_png: bool,
}

fn walk_save_stats(root: &Path) -> DmcResult<SaveDirStats> {
    let mut stats = SaveDirStats {
        size_bytes: 0,
        has_level_dat: false,
        has_session_lock: false,
        has_icon_png: false,
    };
    let mut dirs: Vec<(PathBuf, usize)> = vec![(root.to_path_buf(), 0)];
    while let Some((dir, depth)) = dirs.pop() {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let meta = entry.metadata()?;
            if is_symlink_or_reparse(&meta) || !(meta.is_dir() || meta.is_file()) {
                continue;
            }
            if meta.is_file() {
                stats.size_bytes = stats.size_bytes.saturating_add(meta.len());
                if depth == 0 {
                    if let Some(fname) = entry.file_name().to_str() {
                        match fname {
                            "level.dat" => stats.has_level_dat = true,
                            "session.lock" => stats.has_session_lock = true,
                            "icon.png" => stats.has_icon_png = true,
                            _ => {}
                        }
                    }
                }
            } else {
                dirs.push((entry.path(), depth + 1));
            }
        }
    }
    Ok(stats)
}

fn scan_single_save(candidate: &SaveCandidate) -> DmcResult<SaveSummary> {
    let stats = walk_save_stats(&candidate.path)?;
    let world_meta = if stats.has_level_dat {
        nbt::read_save_metadata_best_effort(&candidate.path)
    } else {
        nbt::SaveWorldMetadata::default()
    };
    let icon_data_url = if stats.has_icon_png {
        nbt::read_save_icon_best_effort(&candidate.path)
    } else {
        None
    };
    Ok(SaveSummary {
        name: candidate.name.clone(),
        rel_path: candidate.rel_path.clone(),
        size_bytes: stats.size_bytes,
        modified_at: candidate.modified_at,
        has_level_dat: stats.has_level_dat,
        has_session_lock: stats.has_session_lock,
        level_name: world_meta.level_name,
        game_type: world_meta.game_type,
        hardcore: world_meta.hardcore,
        allow_commands: world_meta.allow_commands,
        seed: world_meta.seed,
        version_name: world_meta.version_name,
        icon_data_url,
    })
}

/// 只读扫描真实存档，供已检查恢复状态的应用入口调用；多世界场景使用最多 4 线程并行扫描并按名称稳定排序。
pub(crate) fn scan_saves(instance_root: &Path) -> DmcResult<Vec<SaveSummary>> {
    let saves = managed_dir(instance_root, Path::new("saves"))?;
    if !is_directory(&saves)? {
        return Ok(Vec::new());
    }
    let mut candidates = Vec::new();
    for entry in fs::read_dir(saves)? {
        let entry = entry?;
        let meta = entry.metadata()?;
        if !meta.is_dir() || is_symlink_or_reparse(&meta) {
            continue;
        }
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let Ok(rel_path) = save_relative(&name) else {
            continue;
        };
        let modified_at = meta
            .modified()
            .ok()
            .map(DateTime::<Utc>::from)
            .map(|time| time.timestamp());
        candidates.push(SaveCandidate {
            name,
            rel_path,
            path: entry.path(),
            modified_at,
        });
    }

    let mut summaries = if candidates.len() < 2 {
        let mut out = Vec::with_capacity(candidates.len());
        for candidate in &candidates {
            out.push(scan_single_save(candidate)?);
        }
        out
    } else {
        let workers = std::thread::available_parallelism()
            .map(|count| count.get().clamp(2, 4))
            .unwrap_or(2)
            .min(candidates.len());
        let cursor = AtomicUsize::new(0);
        let failed = AtomicBool::new(false);
        std::thread::scope(|scope| -> DmcResult<Vec<SaveSummary>> {
            let mut handles = Vec::with_capacity(workers);
            for _ in 0..workers {
                handles.push(scope.spawn(|| -> DmcResult<Vec<SaveSummary>> {
                    let mut local = Vec::new();
                    loop {
                        if failed.load(Ordering::Relaxed) {
                            return Ok(local);
                        }
                        let idx = cursor.fetch_add(1, Ordering::Relaxed);
                        let Some(candidate) = candidates.get(idx) else {
                            return Ok(local);
                        };
                        match scan_single_save(candidate) {
                            Ok(summary) => local.push(summary),
                            Err(err) => {
                                failed.store(true, Ordering::Relaxed);
                                return Err(err);
                            }
                        }
                    }
                }));
            }
            let mut out = Vec::with_capacity(candidates.len());
            for handle in handles {
                let chunk = handle
                    .join()
                    .map_err(|_| DmcError::internal("Save scan worker panicked"))??;
                out.extend(chunk);
            }
            Ok(out)
        })?
    };

    summaries.sort_unstable_by(|left, right| left.name.cmp(&right.name));
    Ok(summaries)
}
