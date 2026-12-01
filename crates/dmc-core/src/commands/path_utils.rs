//! 宿主机显式路径展开、环境变量替换与各平台默认 `.minecraft` 目录解析工具。

use std::path::{Path, PathBuf};

use crate::error::{DmcError, DmcResult};

/// 前端「默认 `.minecraft` 目录」快捷入口提交的跨平台哨兵值。
pub(in crate::commands) const DEFAULT_MINECRAFT_SENTINEL: &str = "__default__";

/// 展开以 `~`、`%USERPROFILE%` 或 `%APPDATA%` 开头的宿主机路径；非 UTF-8 路径原样返回以免损毁字节。
pub(in crate::commands) fn expand_tilde(path: &Path) -> DmcResult<PathBuf> {
    expand_host_path_with(
        path,
        home_dir_fallback,
        userprofile_dir_fallback,
        appdata_dir_fallback,
    )
}

/// 解析外部 `.minecraft` 目录参数：支持 `"__default__"` 跨平台默认目录哨兵及 `~` / `%APPDATA%` / `%USERPROFILE%` 展开。
pub(in crate::commands) fn resolve_external_mc_dir(path: &Path) -> DmcResult<PathBuf> {
    if let Some(raw) = path.to_str().map(str::trim) {
        if raw == DEFAULT_MINECRAFT_SENTINEL {
            return default_minecraft_dir().ok_or_else(|| {
                DmcError::invalid_params("无法解析系统默认 .minecraft 目录，请输入完整绝对路径。")
            });
        }
    }
    expand_tilde(path)
}

/// 按当前操作系统规范解析官方启动器默认 `.minecraft` 目录：
/// - macOS：`~/Library/Application Support/minecraft`
/// - Windows：`%APPDATA%\.minecraft`
/// - Linux / 其他 Unix：`~/.minecraft`
pub(in crate::commands) fn default_minecraft_dir() -> Option<PathBuf> {
    if cfg!(target_os = "macos") {
        directories::BaseDirs::new()
            .map(|b| b.data_dir().join("minecraft"))
            .or_else(|| {
                home_dir_fallback().map(|h| h.join("Library/Application Support/minecraft"))
            })
    } else if cfg!(windows) {
        appdata_dir_fallback().map(|d| d.join(".minecraft"))
    } else {
        home_dir_fallback().map(|h| h.join(".minecraft"))
    }
}

pub(in crate::commands) fn expand_host_path_with(
    path: &Path,
    home_fn: impl FnOnce() -> Option<PathBuf>,
    userprofile_fn: impl FnOnce() -> Option<PathBuf>,
    appdata_fn: impl FnOnce() -> Option<PathBuf>,
) -> DmcResult<PathBuf> {
    let Some(raw) = path.to_str() else {
        return Ok(path.to_path_buf());
    };
    let trimmed = raw.trim();
    if trimmed == "~" {
        return home_fn()
            .ok_or_else(|| DmcError::invalid_params("无法解析用户主目录，请输入完整绝对路径。"));
    }
    if let Some(rest) = trimmed
        .strip_prefix("~/")
        .or_else(|| trimmed.strip_prefix("~\\"))
    {
        let home = home_fn()
            .ok_or_else(|| DmcError::invalid_params("无法解析用户主目录，请输入完整绝对路径。"))?;
        return Ok(join_relative_segments(home, rest));
    }
    if let Some(rest) = strip_env_prefix_ci(trimmed, "%APPDATA%") {
        let base = appdata_fn().ok_or_else(|| {
            DmcError::invalid_params("无法解析 APPDATA 目录，请输入完整绝对路径。")
        })?;
        return Ok(join_relative_segments(base, rest));
    }
    if let Some(rest) = strip_env_prefix_ci(trimmed, "%USERPROFILE%") {
        let base = userprofile_fn().ok_or_else(|| {
            DmcError::invalid_params("无法解析 USERPROFILE 用户目录，请输入完整绝对路径。")
        })?;
        return Ok(join_relative_segments(base, rest));
    }
    Ok(PathBuf::from(trimmed))
}

fn strip_env_prefix_ci<'a>(input: &'a str, token: &str) -> Option<&'a str> {
    let head = input.get(..token.len())?;
    if !head.eq_ignore_ascii_case(token) {
        return None;
    }
    let rest = &input[token.len()..];
    if rest.is_empty() || rest.starts_with(['/', '\\']) {
        Some(rest)
    } else {
        None
    }
}

fn join_relative_segments(mut base: PathBuf, raw_rel: &str) -> PathBuf {
    // 剥离前导分隔符并按 `/` 与 `\` 拆分，既防止 `~//abs` 覆盖主目录，又兼容跨平台反斜杠子路径。
    for seg in raw_rel
        .trim_start_matches(['/', '\\'])
        .split(['/', '\\'])
        .filter(|s| !s.is_empty() && *s != ".")
    {
        base.push(seg);
    }
    base
}

/// 获取宿主机用户主目录（依次检查 `HOME`、`USERPROFILE` 与系统标准目录）。
pub(in crate::commands) fn home_dir_fallback() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| directories::BaseDirs::new().map(|b| b.home_dir().to_path_buf()))
}

fn userprofile_dir_fallback() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(home_dir_fallback)
}

fn appdata_dir_fallback() -> Option<PathBuf> {
    std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| directories::BaseDirs::new().map(|b| b.data_dir().to_path_buf()))
}
