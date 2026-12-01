//! Open validated instance directories and approved HTTPS destinations using the platform opener.

use std::ffi::OsStr;
use std::process::Stdio;

use dmc_core::{mc::InstanceSubdirKind, security::RedactionExit};
use tauri::State;
use tokio::process::Command;
use url::Url;

use crate::fs_nofollow::{open_bound_dir_under_root, BoundDirChain, BoundOpenErr};
use crate::DesktopState;

#[cfg(any(windows, test))]
#[path = "explorer_path.rs"]
mod explorer_path;

#[tauri::command]
pub(crate) async fn dmc_open_instance_subdir(
    state: State<'_, DesktopState>,
    instance_id: String,
    kind: InstanceSubdirKind,
) -> Result<String, String> {
    let bridge = state.bridge.clone();
    let redactor = state.bridge.core().redactor().clone();
    let bound = tokio::task::spawn_blocking(move || {
        let path = bridge
            .resolve_instance_subdir_host(&instance_id, kind)
            .map_err(|e| redactor.redact_for_exit(RedactionExit::ToolResult, &e.message))?;
        let data = bridge.core().paths().map_err(|_| "数据目录不可用。")?;
        let mut segments = vec!["instances", instance_id.as_str()];
        if kind != InstanceSubdirKind::Root {
            segments.push(
                path.file_name()
                    .and_then(OsStr::to_str)
                    .ok_or("目录名称无效。")?,
            );
        }
        open_bound_dir_under_root(&data.data_root, &segments).map_err(BoundOpenErr::into_string)
    })
    .await
    .map_err(|_| "目录校验任务异常退出。".to_owned())??;
    open_bound_directory(&bound).await?;
    Ok(state.bridge.core().redactor().redact_for_exit(
        RedactionExit::ToolResult,
        &bound.resolved_path.to_string_lossy(),
    ))
}

#[tauri::command]
pub(crate) async fn dmc_open_external_url(
    state: State<'_, DesktopState>,
    url: String,
) -> Result<(), String> {
    let feed = state.bridge.core().config_snapshot().await.update_feed_url;
    let safe = validate_external_url_with_feed(&url, feed.as_deref()).map_err(str::to_owned)?;
    open_with_system(
        system_command(OsStr::new(&safe)),
        "无法启动系统浏览器。",
        "无法获取浏览器启动状态。",
        "系统浏览器未能打开该链接。",
    )
    .await
}

pub(crate) async fn open_directory(path: &std::path::Path) -> Result<(), String> {
    let dir = open_bound_dir_under_root(path, &[]).map_err(BoundOpenErr::into_string)?;
    open_bound_directory(&dir).await
}

async fn open_bound_directory(dir: &BoundDirChain) -> Result<(), String> {
    open_with_system(
        directory_command(dir)?,
        "无法启动系统文件管理器。",
        "无法获取文件管理器状态。",
        "系统文件管理器未能打开目录。",
    )
    .await
}

fn directory_command(dir: &BoundDirChain) -> Result<Command, String> {
    dir.verify_path().map_err(|_| "目录已更换，请重新打开。")?;
    #[cfg(windows)]
    {
        let path = explorer_path::directory_arg(dir.resolved_path.as_os_str())?;
        Ok(system_command(path.as_ref()))
    }
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        unsafe extern "C" {
            fn fchdir(fd: i32) -> i32;
        }
        let cwd = dir.dir_file.try_clone().map_err(|_| "无法绑定目录。")?;
        let mut cmd = system_command(OsStr::new("."));
        // SAFETY: fchdir is async-signal-safe. The child inherits this descriptor until exec
        // and the opener resolves "." from that directory even after a concurrent rename.
        unsafe {
            cmd.pre_exec(move || {
                if fchdir(cwd.as_raw_fd()) < 0 {
                    Err(std::io::Error::last_os_error())
                } else {
                    Ok(())
                }
            });
        }
        Ok(cmd)
    }
}

fn system_command(target: &OsStr) -> Command {
    #[cfg(target_os = "macos")]
    let opener = "open";
    #[cfg(windows)]
    let opener = "explorer";
    #[cfg(target_os = "linux")]
    let opener = "xdg-open";

    let mut command = Command::new(opener);
    command.arg(target);
    command
}

async fn open_with_system(
    mut command: Command,
    spawn_error: &'static str,
    wait_error: &'static str,
    status_error: &'static str,
) -> Result<(), String> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| spawn_error)?;
    #[cfg(windows)]
    {
        let _ = (wait_error, status_error);
        tokio::spawn(async move {
            let _ = child.wait().await;
        });
    }
    #[cfg(not(windows))]
    if !child.wait().await.map_err(|_| wait_error)?.success() {
        return Err(status_error.into());
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn validate_external_url(raw: &str) -> Result<String, &'static str> {
    validate_external_url_with_feed(raw, None)
}

fn contains_encoded_traversal_or_sep(seg: &str) -> bool {
    let lower = seg.to_ascii_lowercase();
    lower == "."
        || lower == ".."
        || lower.contains("%2e")
        || lower.contains("%2f")
        || lower.contains("%5c")
        || lower.contains("%00")
}

/// 用 `Url` 解析并校验规范化 HTTPS origin、精确路径段与 OAuth 端点文件名，返回规范化序列化 URL。
pub(crate) fn validate_external_url_with_feed(
    raw: &str,
    feed_url: Option<&str>,
) -> Result<String, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 512
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
        || trimmed.contains('\\')
    {
        return Err("链接格式无效。");
    }
    let parsed = Url::parse(trimmed).map_err(|_| "仅允许打开合法的官方 HTTPS 页面。")?;
    if parsed.scheme() != "https" || !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("仅允许打开不含内嵌凭据的官方 HTTPS 页面。");
    }
    let Some(host) = parsed.host_str() else {
        return Err("链接缺少有效主机名。");
    };
    let port = parsed.port_or_known_default().unwrap_or(443);
    let segments: Vec<_> = parsed
        .path_segments()
        .into_iter()
        .flatten()
        .filter(|s| !s.is_empty())
        .collect();
    if segments
        .iter()
        .any(|seg| contains_encoded_traversal_or_sep(seg))
    {
        return Err("链接路径包含不允许的段。");
    }

    let matches_feed = feed_url
        .and_then(|f| Url::parse(f.trim()).ok())
        .filter(|f| f.scheme() == "https" && f.username().is_empty() && f.password().is_none())
        .is_some_and(|feed| {
            feed.host_str() == Some(host) && feed.port_or_known_default().unwrap_or(443) == port
        });

    let allowed = matches_feed || (port == 443 && matches_official_page(host, &segments));
    if !allowed {
        return Err("仅允许打开官方发布站、MC 百科、Modrinth、CurseForge 或微软授权页面。");
    }
    Ok(parsed.into())
}

fn matches_official_page(host: &str, segments: &[&str]) -> bool {
    match host {
        "www.mcmod.cn" | "modrinth.com" | "www.curseforge.com" => !segments.is_empty(),
        "github.com" => segments.starts_with(&["MyNameIsZRN", "DeepMcLauncher"]),
        "www.microsoft.com" => segments == ["link"],
        "microsoft.com" => segments == ["devicelogin"],
        "login.live.com" => segments == ["oauth20_remoteconnect.srf"],
        _ => false,
    }
}

#[cfg(test)]
#[path = "native_open_tests.rs"]
mod tests;
