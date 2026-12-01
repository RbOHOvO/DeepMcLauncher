//! 启动器自更新检查处理器（`app.check_update`）。
//!
//! 按 `显式 feed_url` → `config.update_feed_url` → `DMC_UPDATE_URL` 环境变量 → 默认 GitHub Releases API
//! 优先级解析更新源，流式硬限 2 MiB 响应体与 15s 总截止时间，委托 `update_feed` 执行 SemVer 2.0.0 对比与包匹配。

#[path = "update_feed.rs"]
mod feed;

use std::time::Duration;

use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::error::{DmcError, DmcResult};
use crate::types::config::validate_update_feed_url;

use super::schema::result;
use super::schema_extra::CheckUpdateParams;
use super::{cancelled, check_cancel, Invocation};

#[cfg(test)]
pub(crate) use feed::compare_semver;
pub(crate) use feed::parse_update_feed;

/// 默认 GitHub Releases 最新版 API 地址。
pub(crate) const DEFAULT_GITHUB_RELEASES_URL: &str =
    "https://api.github.com/repos/MyNameIsZRN/DeepMcLauncher/releases/latest";
const MAX_FEED_BODY_BYTES: usize = 2 * 1024 * 1024;
const UPDATE_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

/// 查询远端或自定义更新源，对比 SemVer 并返回当前平台推荐安装包与运行中延期标记。
pub(super) async fn check_update(ctx: Invocation<'_>, p: CheckUpdateParams) -> DmcResult<Value> {
    check_cancel(&ctx.cancel)?;
    let config_feed = ctx.core().with_config(|c| c.update_feed_url.clone()).await;
    let env_feed = std::env::var("DMC_UPDATE_URL").ok();
    let url = resolve_feed_url(
        p.feed_url.as_deref(),
        config_feed.as_deref(),
        env_feed.as_deref(),
    )?;

    let deadline = tokio::time::Instant::now() + UPDATE_REQUEST_TIMEOUT;
    let req = ctx
        .core()
        .net_client()
        .current_http()
        .get(url)
        .header("Accept", "application/vnd.github+json, application/json")
        .timeout(UPDATE_REQUEST_TIMEOUT)
        .send();

    let resp = tokio::select! {
        biased;
        () = ctx.cancel.cancelled() => return Err(cancelled()),
        res = tokio::time::timeout_at(deadline, req) => match res {
            Ok(Ok(resp)) => resp,
            Ok(Err(_)) => return Err(DmcError::network("检查更新失败：无法连接更新服务器。")),
            Err(_) => return Err(DmcError::network("检查更新超时：更新服务器未在限定时间内响应。")),
        },
    };
    if !resp.status().is_success() {
        return Err(DmcError::network(format!(
            "更新服务器返回 HTTP {}。",
            resp.status().as_u16()
        )));
    }
    if resp
        .content_length()
        .is_some_and(|n| n > MAX_FEED_BODY_BYTES as u64)
    {
        return Err(DmcError::invalid_params(
            "更新源响应体超过 2 MiB 安全上限。",
        ));
    }
    let bytes = read_bounded_body(resp, MAX_FEED_BODY_BYTES, deadline, &ctx.cancel).await?;

    let deferred = has_active_or_detached_game(&ctx).await?;
    let platform = if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(windows) {
        "windows"
    } else {
        "linux"
    };
    let arch = if cfg!(target_arch = "aarch64") {
        "aarch64"
    } else {
        "x86_64"
    };
    result(parse_update_feed(
        &bytes,
        env!("CARGO_PKG_VERSION"),
        platform,
        arch,
        deferred,
    )?)
}

/// 检查当前是否存在运行中游戏：同时覆盖内存受管进程及重启后经 `active_runs` 对账仍存活的脱管 JVM / 未核实 `STARTING` 记录。
async fn has_active_or_detached_game(ctx: &Invocation<'_>) -> DmcResult<bool> {
    if !ctx
        .core()
        .process_manager()
        .active_run_ids()
        .await
        .is_empty()
    {
        return Ok(true);
    }
    let Some(db) = ctx.core().db_opt().cloned() else {
        return Ok(false);
    };
    tokio::task::spawn_blocking(move || -> DmcResult<bool> {
        db.reconcile_active_runs()?;
        Ok(!db.list_non_exited_runs()?.is_empty())
    })
    .await
    .map_err(|err| DmcError::internal(format!("对账活跃游戏进程任务异常：{err}")))?
}

/// 分块流式读取响应体，在内存中严格限制最大字节数与总截止时间，防止 chunked 恶意源耗尽内存。
async fn read_bounded_body(
    mut resp: reqwest::Response,
    max_bytes: usize,
    deadline: tokio::time::Instant,
    cancel: &CancellationToken,
) -> DmcResult<Vec<u8>> {
    let cap = resp
        .content_length()
        .and_then(|n| usize::try_from(n).ok())
        .map(|n| n.min(max_bytes))
        .unwrap_or(0);
    let mut buf = Vec::with_capacity(cap);
    loop {
        let next = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(cancelled()),
            res = tokio::time::timeout_at(deadline, resp.chunk()) => match res {
                Ok(Ok(chunk)) => chunk,
                Ok(Err(_)) => return Err(DmcError::network("读取更新源响应失败。")),
                Err(_) => return Err(DmcError::network("读取更新源响应超时。")),
            },
        };
        let Some(chunk) = next else {
            break;
        };
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err(DmcError::invalid_params(
                "更新源响应体超过 2 MiB 安全上限。",
            ));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

/// 按优先级解析并校验更新源地址（HTTPS 或本机回环 HTTP）。
pub(crate) fn resolve_feed_url(
    explicit: Option<&str>,
    config_url: Option<&str>,
    env_url: Option<&str>,
) -> DmcResult<url::Url> {
    let raw = [explicit, config_url, env_url]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|s| !s.is_empty())
        .unwrap_or(DEFAULT_GITHUB_RELEASES_URL);
    validate_update_feed_url(raw)
}
