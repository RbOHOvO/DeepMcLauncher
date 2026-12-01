//! 整合包直链 URL 下载导入（`instance.import_url`）与系统浏览器安全打开外部页（`system.open_url`）。

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use futures_util::StreamExt;
use reqwest::Url;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::io::AsyncWriteExt;
use ulid::Ulid;

use crate::commands::handlers_install::{import_instance_authorized, verify_downloaded_hashes};
use crate::commands::schema::result;
use crate::commands::schema_gui::ImportModpackParams;
use crate::commands::{check_cancel, Invocation};
use crate::{DmcError, DmcResult};

pub(super) const MAX_DIRECT_PACK_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const DIRECT_URL_CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_OPEN_URL_LEN: usize = 2048;

const fn default_true() -> bool {
    true
}

/// 从直链 URL 下载整合包（`.mrpack` / `.zip`）并自动新建独立版本的参数。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(in crate::commands) struct ImportUrlParams {
    /// 整合包归档直链（必须为不含凭据的 HTTPS 地址，返回 ZIP / `.mrpack` 实体文件）。
    pub(super) url: String,
    /// 可选自定义版本展示名（省略时沿用整合包清单名称）。
    #[serde(default)]
    pub(super) name: Option<String>,
    /// 导入后是否自动补齐游戏核心、加载器与资源文件（默认 `true`）。
    #[serde(default = "default_true")]
    pub(super) install_core: bool,
    /// 可选期望 64 位 SHA-256 哈希。
    #[serde(default, alias = "sha256")]
    pub(super) expected_sha256: Option<String>,
    /// 可选期望 40 位 SHA-1 哈希。
    #[serde(default, alias = "sha1")]
    pub(super) expected_sha1: Option<String>,
    /// 可选期望 128 位 SHA-512 哈希。
    #[serde(default, alias = "sha512")]
    pub(super) expected_sha512: Option<String>,
}

/// 在宿主机默认浏览器中打开外部 HTTPS 下载页或百科页的参数。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(in crate::commands) struct OpenUrlParams {
    /// 待打开的 HTTPS 网页地址（如夸克网盘、BBSMC、MC百科、CurseForge 官方页面）。
    pub(super) url: String,
}

/// 从直链 URL 下载整合包归档（拒绝 HTML 网页并给出浏览器打开提示），随后自动建版补核心。
pub(in crate::commands) async fn import_url(
    ctx: Invocation<'_>,
    p: ImportUrlParams,
) -> DmcResult<Value> {
    check_cancel(&ctx.cancel)?;
    let parsed = validate_archive_download_url(&p.url)?;
    let sha256 = parse_opt_hex(p.expected_sha256.as_deref(), 64, "expected_sha256")?;
    let sha1 = parse_opt_hex(p.expected_sha1.as_deref(), 40, "expected_sha1")?;
    let sha512 = parse_opt_hex(p.expected_sha512.as_deref(), 128, "expected_sha512")?;

    let ext = if parsed.path().to_ascii_lowercase().ends_with(".mrpack") {
        "mrpack"
    } else {
        "zip"
    };
    let tmp_dir = ctx
        .core()
        .paths()?
        .data_root
        .join("cache/tmp_mod_downloads");
    tokio::fs::create_dir_all(&tmp_dir).await?;
    let tmp_pack = tmp_dir.join(format!("url_pack_{}.{ext}", Ulid::new()));

    let http = ctx.core().net_client().current_http();
    if let Err(err) = download_zip_direct(&http, parsed, &tmp_pack, &ctx.cancel).await {
        let _ = tokio::fs::remove_file(&tmp_pack).await;
        return Err(err);
    }

    if sha256.is_some() || sha1.is_some() || sha512.is_some() {
        let tmp_check = tmp_pack.clone();
        let verify_res = tokio::task::spawn_blocking(move || {
            verify_downloaded_hashes(
                &tmp_check,
                sha256.as_deref(),
                sha1.as_deref(),
                sha512.as_deref(),
            )
        })
        .await
        .map_err(|err| DmcError::internal(format!("直链整合包校验任务异常：{err}")))?;
        if let Err(err) = verify_res {
            let _ = tokio::fs::remove_file(&tmp_pack).await;
            return Err(err);
        }
    }

    let imported = import_instance_authorized(
        ctx,
        ImportModpackParams {
            archive_path: tmp_pack.clone(),
            name: p.name,
            install_core: p.install_core,
        },
    )
    .await;
    let _ = tokio::fs::remove_file(&tmp_pack).await;
    result(imported?)
}

/// 在宿主机默认浏览器中安全打开受检 HTTPS 下载页或项目页面。
pub(in crate::commands) async fn open_url(
    ctx: Invocation<'_>,
    p: OpenUrlParams,
) -> DmcResult<Value> {
    check_cancel(&ctx.cancel)?;
    let safe_url = validate_browser_open_url(&p.url)?;
    let url_for_spawn = safe_url.clone();
    tokio::task::spawn_blocking(move || spawn_browser(&url_for_spawn))
        .await
        .map_err(|err| DmcError::internal(format!("打开浏览器任务异常：{err}")))??;
    Ok(json!({ "opened": true, "url": safe_url }))
}

/// 校验允许交给系统浏览器打开的外部链接：严格限制为不含凭据与控制字符的 `https://` URL。
pub(crate) fn validate_browser_open_url(raw: &str) -> DmcResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_OPEN_URL_LEN
        || trimmed.chars().any(char::is_control)
    {
        return Err(DmcError::invalid_params(
            "url 不能为空、超长或包含控制字符。",
        ));
    }
    let parsed = Url::parse(trimmed).map_err(|_| DmcError::invalid_params("url 不是合法地址。"))?;
    if parsed.scheme() != "https"
        || parsed.host_str().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return Err(DmcError::invalid_params(
            "system.open_url 仅允许打开不含凭据的 HTTPS 网页链接。",
        ));
    }
    Ok(parsed.to_string())
}

fn validate_archive_download_url(raw: &str) -> DmcResult<Url> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return Err(DmcError::invalid_params("url 不能为空或包含控制字符。"));
    }
    let parsed = Url::parse(trimmed).map_err(|_| DmcError::invalid_params("url 不是合法地址。"))?;
    let is_loopback = matches!(
        parsed.host_str(),
        Some("127.0.0.1" | "::1" | "[::1]" | "localhost")
    );
    if parsed.host_str().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || !(parsed.scheme() == "https" || (parsed.scheme() == "http" && is_loopback))
    {
        return Err(DmcError::invalid_params(
            "instance.import_url 仅允许不含凭据的 HTTPS 直链（或本机回环测试地址）。",
        ));
    }
    Ok(parsed)
}

async fn download_zip_direct(
    http: &reqwest::Client,
    url: Url,
    dest: &Path,
    cancel: &tokio_util::sync::CancellationToken,
) -> DmcResult<()> {
    let req = http.get(url).timeout(DIRECT_URL_CONNECT_TIMEOUT).header(
        reqwest::header::USER_AGENT,
        "Mozilla/5.0 (compatible; DeepMinecraft/1.0)",
    );
    let resp = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Err(DmcError::cancelled("直链下载已取消。")),
        res = req.send() => res.map_err(|err| {
            crate::net::client::sanitize_reqwest_error("直链整合包下载", &err.without_url())
        })?,
    };
    let resp = resp.error_for_status().map_err(|err| {
        crate::net::client::sanitize_reqwest_error("直链整合包响应", &err.without_url())
    })?;
    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    if content_type.contains("text/html") || content_type.contains("application/xhtml") {
        return Err(html_webpage_error());
    }
    let mut file = tokio::fs::File::create(dest).await?;
    let mut stream = resp.bytes_stream();
    let mut total: u64 = 0;
    let mut magic = [0u8; 4];
    let mut magic_len = 0usize;
    while let Some(chunk_res) = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Err(DmcError::cancelled("直链下载已取消。")),
        item = stream.next() => item,
    } {
        let chunk = chunk_res.map_err(|err| {
            crate::net::client::sanitize_reqwest_error("直链整合包数据流", &err.without_url())
        })?;
        if magic_len < 4 {
            let take = (4 - magic_len).min(chunk.len());
            magic[magic_len..magic_len + take].copy_from_slice(&chunk[..take]);
            magic_len += take;
            if magic_len == 4 && &magic != b"PK\x03\x04" {
                return Err(html_webpage_error());
            }
        }
        total = total.saturating_add(chunk.len() as u64);
        if total > MAX_DIRECT_PACK_BYTES {
            return Err(DmcError::invalid_params("整合包下载体积超过 2 GiB 上限。"));
        }
        file.write_all(&chunk).await?;
    }
    if magic_len < 4 || &magic != b"PK\x03\x04" {
        return Err(html_webpage_error());
    }
    file.flush().await?;
    Ok(())
}

fn html_webpage_error() -> DmcError {
    DmcError::invalid_params("该链接返回的是网页或非 ZIP 内容，而非整合包直链文件。")
        .with_hint("若为夸克/百度/123网盘或论坛下载页，请改用 system.open_url 为玩家在浏览器打开下载，完成后再用 instance.scan_downloads 扫描导入。")
}

fn parse_opt_hex(raw: Option<&str>, len: usize, field: &str) -> DmcResult<Option<String>> {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if trimmed.len() != len || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(DmcError::invalid_params(format!(
            "{field} 必须是 {len} 位十六进制哈希。"
        )));
    }
    Ok(Some(trimmed.to_ascii_lowercase()))
}

fn spawn_browser(url: &str) -> DmcResult<()> {
    #[cfg(target_os = "macos")]
    let status = Command::new("open").arg(url).status();
    #[cfg(target_os = "windows")]
    let status = Command::new("rundll32")
        .args(["url.dll,FileProtocolHandler", url])
        .status();
    #[cfg(all(unix, not(target_os = "macos")))]
    let status = Command::new("xdg-open").arg(url).status();

    match status {
        Ok(s) if s.success() => Ok(()),
        Ok(s) => Err(DmcError::internal(format!("系统浏览器退出状态异常：{s}"))),
        Err(err) => Err(DmcError::internal(format!("无法启动系统浏览器：{err}"))),
    }
}
