//! Parse Bing and DuckDuckGo result pages and unwrap their redirect URLs.

use base64::Engine;
use url::Url;

use super::{clip_chars, collapse_ws, decode_entities, strip_tags};

/// 单条脱敏前的网页搜索结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SearchHit {
    pub title: String,
    pub url: String,
    pub snippet: String,
}

/// 解析 Bing 搜索结果页中的有机条目并解包跳转链接。
pub(crate) fn parse_bing_html(html: &str, limit: usize) -> Vec<SearchHit> {
    let mut hits = Vec::new();
    for block in html.split("<li class=\"b_algo").skip(1) {
        if hits.len() >= limit {
            break;
        }
        let cap = block.floor_char_boundary(block.len().min(24_000));
        let chunk = &block[..cap];
        let Some(h2) = extract_between(chunk, "<h2", "</h2>") else {
            continue;
        };
        let Some(raw_href) = extract_attr(h2, "href") else {
            continue;
        };
        let url = decode_bing_redirect(&decode_entities(raw_href));
        if !url.starts_with("http://") && !url.starts_with("https://") {
            continue;
        }
        let title = collapse_ws(&strip_tags(h2));
        if title.is_empty() {
            continue;
        }
        let snippet_scope = chunk
            .find("b_caption")
            .map(|pos| &chunk[pos..])
            .unwrap_or(chunk);
        let snippet = extract_between(snippet_scope, "<p", "</p>")
            .map(|p| {
                let body = p.find('>').map_or(p, |gt| &p[gt + 1..]);
                collapse_ws(&strip_tags(body))
            })
            .unwrap_or_default();
        hits.push(SearchHit {
            title: clip_chars(&title, 160).0,
            url,
            snippet: clip_chars(&snippet, 260).0,
        });
    }
    hits
}

/// 解析 DuckDuckGo HTML 版搜索结果条目。
pub(crate) fn parse_ddg_html(html: &str, limit: usize) -> Vec<SearchHit> {
    let mut hits = Vec::new();
    for block in html.split("result__a").skip(1) {
        if hits.len() >= limit {
            break;
        }
        let cap = block.floor_char_boundary(block.len().min(3_000));
        let chunk = &block[..cap];
        let Some(raw_href) = extract_attr(chunk, "href") else {
            continue;
        };
        let url = decode_ddg_redirect(&decode_entities(raw_href));
        if !url.starts_with("http://") && !url.starts_with("https://") {
            continue;
        }
        let Some(gt) = chunk.find('>') else { continue };
        let Some(end_a) = chunk[gt + 1..].find("</a>") else {
            continue;
        };
        let title = collapse_ws(&strip_tags(&chunk[gt + 1..gt + 1 + end_a]));
        if title.is_empty() {
            continue;
        }
        let snippet = chunk
            .find("result__snippet")
            .and_then(|pos| extract_between(&chunk[pos..], ">", "</"))
            .map(|s| collapse_ws(&strip_tags(s)))
            .unwrap_or_default();
        hits.push(SearchHit {
            title: clip_chars(&title, 160).0,
            url,
            snippet: clip_chars(&snippet, 260).0,
        });
    }
    hits
}

fn decode_bing_redirect(raw: &str) -> String {
    bing_target(raw).unwrap_or_else(|| raw.to_owned())
}

fn bing_target(raw: &str) -> Option<String> {
    let parsed = Url::parse(raw).ok()?;
    if !parsed
        .host_str()
        .is_some_and(|host| host.ends_with("bing.com"))
        || !parsed.path().starts_with("/ck/a")
    {
        return None;
    }
    let (_, param) = parsed.query_pairs().find(|(key, _)| key == "u")?;
    let encoded = param.strip_prefix("a1")?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(encoded)
        .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(encoded))
        .ok()?;
    let decoded = String::from_utf8(bytes).ok()?;
    (decoded.starts_with("http://") || decoded.starts_with("https://")).then_some(decoded)
}

fn decode_ddg_redirect(raw: &str) -> String {
    let normalized = if raw.starts_with("//") {
        format!("https:{raw}")
    } else {
        raw.to_owned()
    };
    if let Ok(parsed) = Url::parse(&normalized) {
        if let Some((_, target)) = parsed.query_pairs().find(|(k, _)| k == "uddg") {
            if target.starts_with("http://") || target.starts_with("https://") {
                return target.into_owned();
            }
        }
    }
    normalized
}

fn extract_between<'a>(haystack: &'a str, start_pat: &str, end_pat: &str) -> Option<&'a str> {
    let start = haystack.find(start_pat)?;
    let rest = &haystack[start + start_pat.len()..];
    let end = rest.find(end_pat)?;
    Some(&rest[..end])
}

fn extract_attr<'a>(fragment: &'a str, attr: &str) -> Option<&'a str> {
    let needle = format!("{attr}=\"");
    let start = fragment.find(&needle)? + needle.len();
    let end = fragment[start..].find('"')?;
    Some(&fragment[start..start + end])
}
