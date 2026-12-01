//! 社区整合包生态辅助命令入口：MC百科在线查询与 `~/Downloads` 整合包扫描（直链导入与浏览器打开拆至同级子模块）。

#[path = "handlers_community_url.rs"]
mod url_ops;

use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::commands::path_utils::home_dir_fallback;
use crate::commands::{check_cancel, Invocation};
use crate::content::search::mcmod_search::search_mcmod_online;
use crate::mc::modpack::{inspect_modpack_archive, ModpackPreview};
use crate::{DmcError, DmcResult};

pub(crate) use url_ops::validate_browser_open_url;
use url_ops::MAX_DIRECT_PACK_BYTES;
pub(super) use url_ops::{import_url, open_url, ImportUrlParams, OpenUrlParams};

const fn default_mcmod_limit() -> usize {
    10
}

const fn default_scan_limit() -> usize {
    20
}

/// MC百科在线查询参数。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct SearchMcmodParams {
    /// 中文名、英文名或整合包缩写（如 `"香草纪元"`、`"VEFC"`、`"乌托邦探险之旅"`）。
    pub(super) query: String,
    /// 最多返回条目数（1–30，默认 10）。
    #[serde(default = "default_mcmod_limit")]
    pub(super) limit: usize,
}

/// 扫描宿主机 `~/Downloads`（可选含 `~/Desktop`）已下载整合包的参数。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ScanDownloadsParams {
    /// 可选关键词过滤（匹配文件名或整合包清单名称）。
    #[serde(default)]
    pub(super) query: Option<String>,
    /// 是否同时扫描 `~/Desktop`（默认 `false`，仅扫描 `~/Downloads`）。
    #[serde(default)]
    pub(super) include_desktop: bool,
    /// 最多返回条数（1–50，默认 20）。
    #[serde(default = "default_scan_limit")]
    pub(super) limit: usize,
}

/// 下载目录扫描命中的单个整合包候选文件（路径统一使用 `~/` 前缀，避免脱敏破坏后无法导入）。
#[derive(Clone, Debug, Serialize)]
pub(crate) struct ScannedDownloadEntry {
    /// 可直接传给 `instance.import` 的波浪号相对路径（如 `~/Downloads/VEFC.zip`）。
    pub archive_path: String,
    /// 原始文件名。
    pub file_name: String,
    /// 文件大小（字节）。
    pub size_bytes: u64,
    /// 最后修改时间（ISO 8601 UTC）。
    pub modified_at: String,
    /// 是否被识别为有效 Minecraft 整合包。
    pub is_modpack: bool,
    /// 解析出的整合包摘要（非整合包 ZIP 时为 `None`）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview: Option<ModpackPreview>,
}

/// 联网检索 MC百科，解析中文整合包/模组原名、别名与条目页。
pub(super) async fn search_mcmod(ctx: Invocation<'_>, p: SearchMcmodParams) -> DmcResult<Value> {
    check_cancel(&ctx.cancel)?;
    let http = ctx.core().net_client().current_http();
    let hits = search_mcmod_online(&http, &p.query, p.limit, ctx.cancel.clone()).await?;
    Ok(json!({ "query": p.query.trim(), "hits": hits }))
}

/// 扫描 `~/Downloads`（及可选 `~/Desktop`）中的 `.mrpack` / `.zip` 整合包归档。
pub(super) async fn scan_downloads(
    ctx: Invocation<'_>,
    p: ScanDownloadsParams,
) -> DmcResult<Value> {
    check_cancel(&ctx.cancel)?;
    let home = home_dir_fallback()
        .ok_or_else(|| DmcError::internal("无法定位当前用户主目录以扫描下载文件夹。"))?;
    let query = p
        .query
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);
    let limit = p.limit.clamp(1, 50);
    let include_desktop = p.include_desktop;
    tokio::task::spawn_blocking(move || {
        scan_download_dirs(&home, query.as_deref(), include_desktop, limit)
    })
    .await
    .map_err(|err| DmcError::internal(format!("扫描下载目录任务异常：{err}")))?
}

/// 在给定主目录下扫描 `Downloads`（及可选 `Desktop`）并返回按修改时间倒序排列的归档摘要。
pub(crate) fn scan_download_dirs(
    home: &Path,
    query_lower: Option<&str>,
    include_desktop: bool,
    limit: usize,
) -> DmcResult<Value> {
    let mut dirs: Vec<(&str, PathBuf)> = vec![("~/Downloads", home.join("Downloads"))];
    if include_desktop {
        dirs.push(("~/Desktop", home.join("Desktop")));
    }
    let mut candidates: Vec<(u128, String, String, PathBuf, u64)> = Vec::new();
    let mut scanned_dirs = Vec::new();
    for (tilde_dir, abs_dir) in dirs {
        let Ok(read_dir) = std::fs::read_dir(&abs_dir) else {
            continue;
        };
        scanned_dirs.push(tilde_dir.to_owned());
        for entry in read_dir.flatten() {
            let path = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if !meta.file_type().is_file() || meta.len() == 0 || meta.len() > MAX_DIRECT_PACK_BYTES
            {
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let lower = name.to_ascii_lowercase();
            if !(lower.ends_with(".mrpack") || lower.ends_with(".zip")) {
                continue;
            }
            let mtime_ms = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_millis())
                .unwrap_or(0);
            candidates.push((
                mtime_ms,
                format!("{tilde_dir}/{name}"),
                name.to_owned(),
                path,
                meta.len(),
            ));
        }
    }
    candidates.sort_by_key(|a| std::cmp::Reverse(a.0));

    let mut files = Vec::new();
    for (mtime_ms, tilde_path, file_name, abs_path, size_bytes) in candidates {
        if files.len() >= limit {
            break;
        }
        let preview = inspect_modpack_archive(&abs_path).ok();
        if let Some(q) = query_lower {
            let name_hit = file_name.to_ascii_lowercase().contains(q);
            let pack_hit = preview
                .as_ref()
                .is_some_and(|pv| pv.name.to_ascii_lowercase().contains(q));
            if !name_hit && !pack_hit {
                continue;
            }
        }
        let secs = i64::try_from(mtime_ms / 1000).unwrap_or(0);
        let modified_at = DateTime::<Utc>::from_timestamp(secs, 0)
            .map(|dt| dt.to_rfc3339())
            .unwrap_or_default();
        files.push(ScannedDownloadEntry {
            archive_path: tilde_path,
            file_name,
            size_bytes,
            modified_at,
            is_modpack: preview.is_some(),
            preview,
        });
    }
    Ok(json!({
        "scanned_dirs": scanned_dirs,
        "count": files.len(),
        "files": files,
    }))
}
