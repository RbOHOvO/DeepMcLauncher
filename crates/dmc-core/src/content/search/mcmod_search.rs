//! MC百科（`mcmod.cn`）在线中英对照搜索解析器，用于解析中文整合包/模组原名、别名与百科条目页。

use std::time::Duration;

use reqwest::{Client, Url};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::error::{DmcError, DmcResult};
use crate::net::client::sanitize_reqwest_error;

use super::check_cancel;

/// MC百科站内搜索正式地址。
pub const MCMOD_SEARCH_BASE_URL: &str = "https://search.mcmod.cn/s";

const MAX_MCMOD_HTML_BYTES: usize = 512 * 1024;
const MCMOD_REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// MC百科单条搜索结果。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct McmodSearchHit {
    /// 清洗 HTML 标签后的标题（常含 `[缩写] 中文名 (English Name)`）。
    pub title: String,
    /// 规范化的 HTTPS 百科详情页链接。
    pub url: String,
    /// 条目类型（`"modpack"` / `"mod"` / `"item"` / `"post"` / `"page"`）。
    pub kind: String,
    /// 可选的百科数字 ID（`/modpack/<id>.html` 或 `/class/<id>.html`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcmod_id: Option<i64>,
    /// 条目正文摘要片段（已去标签并截断）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub snippet: String,
}

/// 联网查询 MC百科（`search.mcmod.cn`）并解析结构化条目列表。
pub async fn search_mcmod_online(
    http: &Client,
    query: &str,
    limit: usize,
    cancel: CancellationToken,
) -> DmcResult<Vec<McmodSearchHit>> {
    search_mcmod_with_base(http, MCMOD_SEARCH_BASE_URL, query, limit, cancel).await
}

/// 使用自定义搜索入口地址查询 MC百科（供离线单测使用）。
pub async fn search_mcmod_with_base(
    http: &Client,
    base_url: &str,
    query: &str,
    limit: usize,
    cancel: CancellationToken,
) -> DmcResult<Vec<McmodSearchHit>> {
    check_cancel(&cancel)?;
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Err(DmcError::invalid_params("query 不能为空。"));
    }
    let cap = limit.clamp(1, 30);
    let mut url = Url::parse(base_url)
        .map_err(|_| DmcError::invalid_params("Invalid MCMOD search endpoint"))?;
    url.query_pairs_mut().append_pair("key", trimmed);
    let request = http
        .get(url)
        .timeout(MCMOD_REQUEST_TIMEOUT)
        .header(
            reqwest::header::USER_AGENT,
            "Mozilla/5.0 (compatible; DeepMinecraft/1.0)",
        )
        .header(reqwest::header::ACCEPT, "text/html,application/xhtml+xml");

    let html = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Err(DmcError::cancelled("MCMOD search cancelled")),
        res = async {
            let resp = request.send().await
                .map_err(|err| sanitize_reqwest_error("MCMOD search", &err.without_url()))?;
            let bytes = resp.error_for_status()
                .map_err(|err| sanitize_reqwest_error("MCMOD search", &err.without_url()))?
                .bytes().await
                .map_err(|err| sanitize_reqwest_error("MCMOD search", &err.without_url()))?;
            let slice = &bytes[..bytes.len().min(MAX_MCMOD_HTML_BYTES)];
            Ok::<String, DmcError>(String::from_utf8_lossy(slice).into_owned())
        } => res?,
    };
    Ok(parse_mcmod_search_html(&html, cap))
}

/// 离线解析 MC百科搜索结果 HTML，提取标题、百科链接、条目类型与摘要。
pub fn parse_mcmod_search_html(html: &str, limit: usize) -> Vec<McmodSearchHit> {
    if limit == 0 {
        return Vec::new();
    }
    let mut hits = Vec::new();
    let mut cursor = html;
    while let Some(pos) = cursor.find("<div class=\"result-item\"") {
        cursor = &cursor[pos + 24..];
        let end = cursor
            .find("<div class=\"result-item\"")
            .unwrap_or(cursor.len());
        let block = &cursor[..end];
        if let Some(hit) = parse_result_block(block) {
            hits.push(hit);
        }
    }
    // 若页面改版无 result-item 包裹，回退按 <div class="head"> 提取。
    if hits.is_empty() {
        let mut head_cur = html;
        while let Some(pos) = head_cur.find("<div class=\"head\">") {
            head_cur = &head_cur[pos + 18..];
            let end = head_cur.find("</div>").unwrap_or(head_cur.len());
            if let Some((url, title)) = extract_anchor(&head_cur[..end]) {
                let (kind, mcmod_id) = classify_mcmod_url(&url);
                hits.push(McmodSearchHit {
                    title,
                    url,
                    kind,
                    mcmod_id,
                    snippet: String::new(),
                });
            }
        }
    }
    // 优先展示整合包与模组条目，其余帖子/物品保留在其后。
    hits.sort_by_key(|h| match h.kind.as_str() {
        "modpack" => 0u8,
        "mod" => 1,
        "item" => 2,
        "post" => 3,
        _ => 4,
    });
    hits.truncate(limit);
    hits
}

fn parse_result_block(block: &str) -> Option<McmodSearchHit> {
    let head_start = block.find("<div class=\"head\">")?;
    let head_rest = &block[head_start + 18..];
    let head_end = head_rest.find("</div>")?;
    let (url, title) = extract_anchor(&head_rest[..head_end])?;
    let (kind, mcmod_id) = classify_mcmod_url(&url);
    let snippet = block
        .find("<div class=\"body\">")
        .and_then(|start| {
            let rest = &block[start + 18..];
            let end = rest.find("</div>")?;
            let clean = normalize_whitespace(&strip_html_tags(&rest[..end]));
            Some(truncate_chars(&clean, 160))
        })
        .unwrap_or_default();
    Some(McmodSearchHit {
        title,
        url,
        kind,
        mcmod_id,
        snippet,
    })
}

fn extract_anchor(fragment: &str) -> Option<(String, String)> {
    let mut rest = fragment;
    // 跳过前置类型徽章链接（若有），优先取包含完整标题的最后/主 <a>。
    let mut chosen: Option<(String, String)> = None;
    while let Some(a_pos) = rest.find("<a ") {
        rest = &rest[a_pos + 3..];
        let tag_end = rest.find('>')?;
        let attrs = &rest[..tag_end];
        let body_rest = &rest[tag_end + 1..];
        let close = body_rest.find("</a>")?;
        let href = extract_attr(attrs, "href")?;
        let text = normalize_whitespace(&strip_html_tags(&body_rest[..close]));
        if !href.is_empty() && !text.is_empty() {
            let normalized_url = normalize_mcmod_url(&href);
            if let Some(url) = normalized_url {
                chosen = Some((url, text));
            }
        }
        rest = &body_rest[close + 4..];
    }
    chosen
}

fn extract_attr(attrs: &str, name: &str) -> Option<String> {
    let needle = format!("{name}=\"");
    if let Some(start) = attrs.find(&needle) {
        let rest = &attrs[start + needle.len()..];
        let end = rest.find('"')?;
        return Some(unescape_html(&rest[..end]));
    }
    let needle_sq = format!("{name}='");
    if let Some(start) = attrs.find(&needle_sq) {
        let rest = &attrs[start + needle_sq.len()..];
        let end = rest.find('\'')?;
        return Some(unescape_html(&rest[..end]));
    }
    None
}

fn normalize_mcmod_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let full = if trimmed.starts_with("//") {
        format!("https:{trimmed}")
    } else if trimmed.starts_with('/') {
        format!("https://www.mcmod.cn{trimmed}")
    } else {
        trimmed.to_owned()
    };
    let parsed = Url::parse(&full).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    if matches!(parsed.scheme(), "http" | "https")
        && (host == "mcmod.cn" || host.ends_with(".mcmod.cn"))
    {
        Some(full.replace("http://", "https://"))
    } else {
        None
    }
}

fn classify_mcmod_url(url: &str) -> (String, Option<i64>) {
    let extract_id = |prefix: &str| -> Option<i64> {
        let rest = url.split_once(prefix)?.1;
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        digits.parse::<i64>().ok().filter(|id| *id > 0)
    };
    if let Some(id) = extract_id("/modpack/") {
        return ("modpack".to_owned(), Some(id));
    }
    if let Some(id) = extract_id("/class/") {
        return ("mod".to_owned(), Some(id));
    }
    if url.contains("/item/") {
        return ("item".to_owned(), extract_id("/item/"));
    }
    if url.contains("/post/") {
        return ("post".to_owned(), extract_id("/post/"));
    }
    ("page".to_owned(), None)
}

fn strip_html_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_tag = false;
    for ch in input.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    unescape_html(&out)
}

fn unescape_html(input: &str) -> String {
    input
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ")
}

fn normalize_whitespace(input: &str) -> String {
    input.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn truncate_chars(input: &str, max_chars: usize) -> String {
    let mut chars = input.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}
