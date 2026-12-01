//! Minecraft 启动前平台原生动态库（`.dll` / `.dylib` / `.jnilib` / `.so`）安全解包器。
//!
//! 严格通过 `BoundDir` 逐级绑定目标目录并以独占临时普通文件原子替换（严禁跟随符号链接或重解析点），
//! 默认绑定 `<game_dir>/.dmc/natives`，强多开支持按 `run_id` 隔离 `<game_dir>/.dmc/natives-runs/<run_id>`。

use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};
use zip::ZipArchive;

use crate::error::{DmcError, DmcResult};
use crate::java::platform::HostPlatform;
use crate::mc::manifest::{maven_coord_to_rel_path, RuleContext, VersionJson};
use crate::mc::pool::SharedPool;
use crate::storage::dir_handle::BoundDir;
use crate::storage::metadata_dir::open_regular_nofollow;
use crate::storage::validate_id;

const MAX_NATIVE_ENTRY_BYTES: u64 = 64 * 1024 * 1024;
const MAX_NATIVE_ENTRIES_PER_JAR: usize = 512;

/// 在阻塞线程池中按受信任 `game_dir` 与可选 `run_isolation_id` 安全绑定并解包原生库，返回实际 `natives_dir`。
pub async fn prepare_natives_for_game_dir_async(
    version: VersionJson,
    pool: SharedPool,
    host: HostPlatform,
    game_dir: PathBuf,
    run_isolation_id: Option<String>,
) -> DmcResult<PathBuf> {
    Ok(
        prepare_guarded(version, pool, host, game_dir, run_isolation_id)
            .await?
            .transfer(),
    )
}

/// Owns the isolated directory until extraction and launch preparation have succeeded.
/// Returning this guard from the blocking task also cleans up an abandoned async result.
pub(crate) struct PreparedNatives {
    pub(crate) path: PathBuf,
    cleanup: Option<(BoundDir, String)>,
}

impl PreparedNatives {
    pub(crate) fn transfer(mut self) -> PathBuf {
        self.cleanup = None;
        std::mem::take(&mut self.path)
    }
}

impl Drop for PreparedNatives {
    fn drop(&mut self) {
        if let Some((parent, id)) = &self.cleanup {
            let _ = parent.remove_dir_tree_bound(id);
        }
    }
}

pub(crate) async fn prepare_guarded(
    version: VersionJson,
    pool: SharedPool,
    host: HostPlatform,
    game_dir: PathBuf,
    run_id: Option<String>,
) -> DmcResult<PreparedNatives> {
    tokio::task::spawn_blocking(move || {
        extract_guarded(&version, &pool, host, &game_dir, run_id.as_deref())
    })
    .await
    .map_err(|err| DmcError::internal(format!("原生库解包任务异常: {err}")))?
}

/// 从已存在的 `game_dir` 逐级通过 `BoundDir` 绑定并创建 `.dmc/natives`（或 `.dmc/natives-runs/<run_id>`），
/// 解包当前平台全部原生库并返回供 `-Djava.library.path` / `${natives_directory}` 使用的目录路径。
pub fn prepare_natives_for_game_dir(
    version: &VersionJson,
    pool: &SharedPool,
    host: HostPlatform,
    game_dir: &Path,
    run_isolation_id: Option<&str>,
) -> DmcResult<PathBuf> {
    Ok(extract_guarded(version, pool, host, game_dir, run_isolation_id)?.transfer())
}

fn extract_guarded(
    version: &VersionJson,
    pool: &SharedPool,
    host: HostPlatform,
    game_dir: &Path,
    run_isolation_id: Option<&str>,
) -> DmcResult<PreparedNatives> {
    let bound_game = BoundDir::open_trusted_root(game_dir)?;
    let bound_dmc = bound_game.child(".dmc", true)?;
    let (bound_natives, cleanup) = match run_isolation_id {
        Some(run_id) => {
            validate_id(run_id)?;
            let parent = bound_dmc.child("natives-runs", true)?;
            (
                parent.create_child(run_id)?,
                Some((parent, run_id.to_owned())),
            )
        }
        None => (bound_dmc.child("natives", true)?, None),
    };
    let prepared = PreparedNatives {
        path: bound_natives.path().to_owned(),
        cleanup,
    };
    let _ = extract_natives_into_bound(&bound_natives, version, pool, host)?;
    Ok(prepared)
}

/// 在阻塞线程池中通过 `BoundDir` 安全清理强多开隔离目录 `<game_dir>/.dmc/natives-runs/<run_id>`。
pub async fn cleanup_isolated_natives_dir_async(game_dir: PathBuf, run_id: String) {
    let _ =
        tokio::task::spawn_blocking(move || cleanup_isolated_natives_dir(&game_dir, &run_id)).await;
}

/// 清理强多开运行退出或孵化失败后遗留的 `<game_dir>/.dmc/natives-runs/<run_id>` 隔离目录（拒绝跟随软链）。
pub(crate) fn cleanup_isolated_natives_dir(game_dir: &Path, run_id: &str) {
    if validate_id(run_id).is_err() {
        return;
    }
    let Ok(bound_game) = BoundDir::open_trusted_root(game_dir) else {
        return;
    };
    let Ok(Some(runs_dir)) = bound_game.open_subdir(Path::new(".dmc/natives-runs")) else {
        return;
    };
    let _ = runs_dir.remove_dir_tree_bound(run_id);
}

/// 在阻塞线程池中执行启动前原生库解包，避免阻塞异步运行时。
pub async fn extract_natives_for_launch_async(
    version: VersionJson,
    pool: SharedPool,
    host: HostPlatform,
    natives_dir: PathBuf,
) -> DmcResult<usize> {
    tokio::task::spawn_blocking(move || {
        extract_natives_for_launch(&version, &pool, host, &natives_dir)
    })
    .await
    .map_err(|err| DmcError::internal(format!("原生库解包任务异常: {err}")))?
}

/// 通过 `BoundDir` 安全绑定并创建 `natives_dir`，为当前平台原子解包所有生效原生分类器动态库。
pub fn extract_natives_for_launch(
    version: &VersionJson,
    pool: &SharedPool,
    host: HostPlatform,
    natives_dir: &Path,
) -> DmcResult<usize> {
    let bound_natives = BoundDir::open_or_create_trusted_root(natives_dir)?;
    extract_natives_into_bound(&bound_natives, version, pool, host)
}

fn extract_natives_into_bound(
    bound_natives: &BoundDir,
    version: &VersionJson,
    pool: &SharedPool,
    host: HostPlatform,
) -> DmcResult<usize> {
    let rule_ctx = RuleContext::for_platform(host);
    let mut jar_paths: Vec<PathBuf> = Vec::new();
    for lib in version.active_libraries(&rule_ctx) {
        let Some((classifier, artifact)) =
            VersionJson::resolve_native_classifier_and_artifact(lib, host.os, host.arch)
        else {
            continue;
        };
        let rel = match &artifact.path {
            Some(p) if !p.is_empty() => p.clone(),
            _ => maven_coord_to_rel_path(&format!("{}:{classifier}", lib.name))?,
        };
        let jar_path = pool.library_path(&rel)?;
        if std::fs::symlink_metadata(&jar_path)
            .is_ok_and(|m| m.is_file() && !crate::storage::paths::is_symlink_or_reparse(&m))
        {
            jar_paths.push(jar_path);
        }
    }
    if jar_paths.is_empty() {
        return Ok(0);
    }

    let mut extracted = 0usize;
    for jar_path in jar_paths {
        extracted += extract_native_jar_bound(&jar_path, bound_natives)?;
    }
    Ok(extracted)
}

fn extract_native_jar_bound(jar_path: &Path, bound_natives: &BoundDir) -> DmcResult<usize> {
    let (file, _) = open_regular_nofollow(jar_path)?;
    let mut archive = ZipArchive::new(std::io::BufReader::new(file))
        .map_err(|err| DmcError::invalid_params(format!("无法读取原生库 JAR: {err}")))?;
    let total = archive.len();
    if total > MAX_NATIVE_ENTRIES_PER_JAR {
        return Err(DmcError::invalid_params("原生库 JAR 条目数量超限。"));
    }

    let mut count = 0usize;
    for idx in 0..total {
        let entry = archive
            .by_index(idx)
            .map_err(|err| DmcError::invalid_params(format!("读取原生库条目失败: {err}")))?;
        if entry.is_dir() {
            continue;
        }
        let raw_name = entry.name().replace('\\', "/");
        if raw_name.starts_with("META-INF/") || raw_name.contains("..") {
            continue;
        }
        let Some(file_name) = Path::new(&raw_name).file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !is_native_binary_name(file_name) {
            continue;
        }
        let expected_size = entry.size();
        if expected_size > MAX_NATIVE_ENTRY_BYTES {
            return Err(DmcError::invalid_params("原生库文件体积超限。"));
        }

        let target = bound_natives.try_clone()?.file(Path::new(file_name))?;
        let mut buf = Vec::with_capacity(expected_size.min(4 * 1024 * 1024) as usize);
        entry
            .take(MAX_NATIVE_ENTRY_BYTES + 1)
            .read_to_end(&mut buf)?;
        if buf.len() as u64 > MAX_NATIVE_ENTRY_BYTES {
            return Err(DmcError::invalid_params("原生库解压内容超限。"));
        }

        let expected_sha = hex::encode(Sha256::digest(&buf));
        if target.sha()?.as_deref() == Some(expected_sha.as_str()) {
            continue;
        }
        target.replace(|out| out.write_all(&buf).map_err(Into::into))?;
        count += 1;
    }
    Ok(count)
}

fn is_native_binary_name(file_name: &str) -> bool {
    if file_name.is_empty()
        || file_name.starts_with('.')
        || file_name.contains(['/', '\\', ':', '\0'])
    {
        return false;
    }
    let lower = file_name.to_ascii_lowercase();
    lower.ends_with(".dll")
        || lower.ends_with(".dylib")
        || lower.ends_with(".jnilib")
        || lower.ends_with(".so")
        || lower.contains(".so.")
}

#[cfg(test)]
#[path = "natives_tests.rs"]
mod tests;
