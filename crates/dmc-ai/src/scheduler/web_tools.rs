//! 通用联网检索与受 SSRF 保护的网页正文提取工具（`web.search` / `web.fetch`）。

use std::time::Duration;

use dmc_core::security::RedactionExit;
use dmc_core::{AppCore, DmcError, DmcResult, ProxyKind};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;
use url::Url;

pub(crate) use super::web_html::{
    clip_chars, extract_html_title, html_to_readable_text, parse_bing_html, parse_ddg_html,
    SearchHit,
};
pub(crate) use super::web_url::validate_public_web_url;
use super::web_url::verify_dns_public;

const SEARCH_TIMEOUT_SECS: u64 = 12;
const FETCH_TIMEOUT_SECS: u64 = 15;
const MAX_SEARCH_HTML_BYTES: usize = 384 * 1024;
const MAX_FETCH_BODY_BYTES: usize = 512 * 1024;
const MAX_REDIRECTS: usize = 5;
const BROWSER_UA: &str =
    "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

/// 执行只读网页检索：优先 Bing（国内直连友好），无结果或失败时自动回退 DuckDuckGo HTML。
pub(super) async fn execute_web_search(
    core: &AppCore,
    args: &Value,
    cancel: &CancellationToken,
) -> DmcResult<Value> {
    let query = args["query"].as_str().unwrap_or_default().trim();
    if query.is_empty() {
        return Err(DmcError::invalid_params("搜索关键词不能为空。"));
    }
    if query.chars().count() > 240 {
        return Err(DmcError::invalid_params(
            "搜索关键词过长（上限 240 字符）。",
        ));
    }
    let max_results = args["max_results"]
        .as_u64()
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(5)
        .clamp(1, 8);
    let client = core.net_client().build_http_client_with(
        Some(Duration::from_secs(SEARCH_TIMEOUT_SECS)),
        reqwest::redirect::Policy::limited(4),
    )?;
    let redactor = core.redactor();

    let (engine, hits) = match search_bing(&client, query, max_results, cancel).await {
        Ok(hits) if !hits.is_empty() => ("bing", hits),
        bing_res => {
            if cancel.is_cancelled() {
                return Err(DmcError::cancelled("已取消网页搜索。"));
            }
            match search_ddg(&client, query, max_results, cancel).await {
                Ok(hits) => ("duckduckgo", hits),
                Err(ddg_err) => match bing_res {
                    Ok(empty) => ("bing", empty),
                    Err(_) => return Err(ddg_err),
                },
            }
        }
    };

    let safe_hits: Vec<Value> = hits
        .into_iter()
        .take(max_results)
        .map(|hit| {
            json!({
                "title": redactor.redact_for_exit(RedactionExit::ToolResult, &hit.title),
                "url": redactor.redact_for_exit(RedactionExit::ToolResult, &hit.url),
                "snippet": redactor.redact_for_exit(RedactionExit::ToolResult, &hit.snippet),
            })
        })
        .collect();
    Ok(json!({
        "engine": engine,
        "query": redactor.redact_for_exit(RedactionExit::ToolResult, query),
        "count": safe_hits.len(),
        "results": safe_hits,
    }))
}

/// 在严格 SSRF 防护下抓取指定公网 HTTP(S) 网页并提取脱敏可读正文。
pub(super) async fn execute_web_fetch(
    core: &AppCore,
    args: &Value,
    cancel: &CancellationToken,
) -> DmcResult<Value> {
    let raw_url = args["url"].as_str().unwrap_or_default().trim();
    if raw_url.is_empty() {
        return Err(DmcError::invalid_params("网页 URL 不能为空。"));
    }
    let max_chars = args["max_chars"]
        .as_u64()
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(8_000)
        .clamp(500, 16_000);

    let mut current = validate_public_web_url(raw_url)?;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(FETCH_TIMEOUT_SECS);
    let mut response = None;
    for _ in 0..=MAX_REDIRECTS {
        let client = tokio::time::timeout_at(deadline, fetch_hop_client(core, &current, cancel))
            .await
            .map_err(|_| DmcError::network("网页请求超时。"))??;
        let req = client
            .get(current.clone())
            .header(reqwest::header::USER_AGENT, BROWSER_UA)
            .header(
                reqwest::header::ACCEPT,
                "text/html,application/json,text/plain,*/*;q=0.5",
            )
            .header(reqwest::header::ACCEPT_LANGUAGE, "zh-CN,zh;q=0.9,en;q=0.8");
        let resp = send_cancelable(req, deadline, cancel).await?;
        if resp.status().is_redirection() {
            let Some(loc) = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
            else {
                response = Some(resp);
                break;
            };
            let next = current
                .join(loc.trim())
                .map_err(|_| DmcError::network("目标网页返回了无效的重定向地址。"))?;
            current = validate_public_web_url(next.as_str())?;
            continue;
        }
        response = Some(resp);
        break;
    }
    let resp = response.ok_or_else(|| DmcError::network("网页重定向次数超过安全上限。"))?;
    let status = resp.status().as_u16();
    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("text/plain")
        .to_owned();
    let ct_lower = content_type.to_ascii_lowercase();
    let is_text = ct_lower.starts_with("text/")
        || ct_lower.contains("json")
        || ct_lower.contains("xml")
        || ct_lower.contains("javascript");
    if !is_text {
        return Err(DmcError::invalid_params(format!(
            "仅支持读取网页或文本类响应，当前类型为 {content_type}。"
        )));
    }

    let (bytes, budget_truncated) =
        crate::http_read::read_response_preview(resp, MAX_FETCH_BODY_BYTES, deadline, cancel)
            .await
            .into_web_body()?;
    let raw_text = String::from_utf8_lossy(&bytes);
    let (title, extracted) = if ct_lower.contains("html") {
        (
            extract_html_title(&raw_text),
            html_to_readable_text(&raw_text),
        )
    } else {
        (String::new(), raw_text.into_owned())
    };
    let redactor = core.redactor();
    let safe_title = redactor.redact_for_exit(RedactionExit::ToolResult, &title);
    let safe_content = redactor.redact_for_exit(RedactionExit::ToolResult, &extracted);
    let (clipped, truncated) = clip_chars(&safe_content, max_chars);
    Ok(json!({
        "url": redactor.redact_for_exit(RedactionExit::ToolResult, raw_url),
        "final_url": redactor.redact_for_exit(RedactionExit::ToolResult, current.as_str()),
        "status": status,
        "content_type": content_type,
        "title": safe_title,
        "truncated": truncated || budget_truncated,
        "content": clipped,
    }))
}

/// Core's HTTP, system and SOCKS5h proxies may resolve the destination independently.
/// Only numeric public destinations can be forwarded through those transports without a
/// second DNS decision. Do not fall back to a direct connection when a proxy is configured.
async fn fetch_hop_client(
    core: &AppCore,
    url: &Url,
    cancel: &CancellationToken,
) -> DmcResult<reqwest::Client> {
    let proxy = core.config_snapshot().await.network.proxy_kind;
    if proxy != ProxyKind::Direct && matches!(url.host(), Some(url::Host::Domain(_))) {
        return Err(DmcError::sandbox_violation(
            "当前代理会独立解析域名，无法锁定已验证地址。代理模式下网页读取仅支持公网 IP 地址。",
        ));
    }
    let addrs = verify_dns_public(core.net_client(), url, cancel).await?;
    if proxy == ProxyKind::Direct {
        return pinned_direct_client(url, &addrs);
    }
    core.net_client().build_http_client_with(
        Some(Duration::from_secs(FETCH_TIMEOUT_SECS)),
        reqwest::redirect::Policy::none(),
    )
}

// reqwest applies resolve_to_addrs on top of this resolver. An unexpected hostname can
// never fall through to a fresh OS resolution, even if connector normalization changes.
struct PinnedOnlyDns;

impl reqwest::dns::Resolve for PinnedOnlyDns {
    fn resolve(&self, _: reqwest::dns::Name) -> reqwest::dns::Resolving {
        Box::pin(async { Err("web.fetch destination has no validated DNS pin".into()) })
    }
}

fn pinned_direct_client(url: &Url, addrs: &[std::net::SocketAddr]) -> DmcResult<reqwest::Client> {
    let host = url
        .host_str()
        .ok_or_else(|| DmcError::invalid_params("网页 URL 缺少主机名。"))?;
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(FETCH_TIMEOUT_SECS))
        .dns_resolver(std::sync::Arc::new(PinnedOnlyDns))
        .resolve_to_addrs(host, addrs)
        .build()
        .map_err(|err| dmc_core::net::sanitize_reqwest_error("网页客户端初始化失败", &err))
}

async fn send_cancelable(
    req: reqwest::RequestBuilder,
    deadline: tokio::time::Instant,
    cancel: &CancellationToken,
) -> DmcResult<reqwest::Response> {
    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(DmcError::cancelled("已取消网络请求。")),
        res = tokio::time::timeout_at(deadline, req.send()) => match res {
            Ok(Ok(resp)) => Ok(resp),
            Ok(Err(err)) => Err(DmcError::network(format!("网页请求失败：{}", err.without_url()))),
            Err(_) => Err(DmcError::network("网页请求超时。")),
        }
    }
}

async fn search_bing(
    client: &reqwest::Client,
    query: &str,
    limit: usize,
    cancel: &CancellationToken,
) -> DmcResult<Vec<SearchHit>> {
    let mut url = Url::parse("https://cn.bing.com/search").expect("valid static url");
    url.query_pairs_mut()
        .append_pair("q", query)
        .append_pair("setlang", "zh-CN")
        .append_pair("count", &limit.max(6).to_string());
    let deadline = tokio::time::Instant::now() + Duration::from_secs(SEARCH_TIMEOUT_SECS);
    let resp = send_cancelable(
        client
            .get(url)
            .header(reqwest::header::USER_AGENT, BROWSER_UA)
            .header(reqwest::header::ACCEPT_LANGUAGE, "zh-CN,zh;q=0.9,en;q=0.8"),
        deadline,
        cancel,
    )
    .await?;
    if !resp.status().is_success() {
        return Err(DmcError::network(format!(
            "Bing 返回 HTTP {}",
            resp.status().as_u16()
        )));
    }
    let (bytes, _) =
        crate::http_read::read_response_preview(resp, MAX_SEARCH_HTML_BYTES, deadline, cancel)
            .await
            .into_web_body()?;
    Ok(parse_bing_html(&String::from_utf8_lossy(&bytes), limit))
}

async fn search_ddg(
    client: &reqwest::Client,
    query: &str,
    limit: usize,
    cancel: &CancellationToken,
) -> DmcResult<Vec<SearchHit>> {
    let mut url = Url::parse("https://html.duckduckgo.com/html/").expect("valid static url");
    url.query_pairs_mut().append_pair("q", query);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(SEARCH_TIMEOUT_SECS);
    let resp = send_cancelable(
        client
            .get(url)
            .header(reqwest::header::USER_AGENT, BROWSER_UA)
            .header(reqwest::header::ACCEPT_LANGUAGE, "zh-CN,zh;q=0.9,en;q=0.8"),
        deadline,
        cancel,
    )
    .await?;
    if !resp.status().is_success() {
        return Err(DmcError::network(format!(
            "DuckDuckGo 返回 HTTP {}",
            resp.status().as_u16()
        )));
    }
    let (bytes, _) =
        crate::http_read::read_response_preview(resp, MAX_SEARCH_HTML_BYTES, deadline, cancel)
            .await
            .into_web_body()?;
    Ok(parse_ddg_html(&String::from_utf8_lossy(&bytes), limit))
}

#[cfg(test)]
mod tests;
