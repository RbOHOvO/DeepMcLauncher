//! Convert fetched HTML to readable text and expose search-result parsing for web tools.

use std::borrow::Cow;

mod search;
pub(crate) use search::{parse_bing_html, parse_ddg_html, SearchHit};

/// 提取 HTML `<title>` 标题并解码实体。
pub(crate) fn extract_html_title(html: &str) -> String {
    let low = html.to_ascii_lowercase();
    let Some(start) = low.find("<title") else {
        return String::new();
    };
    let Some(gt) = low[start..].find('>') else {
        return String::new();
    };
    let body_start = start + gt + 1;
    let Some(end) = low[body_start..].find("</title>") else {
        return String::new();
    };
    collapse_ws(&decode_entities(&html[body_start..body_start + end]))
}

/// 将 HTML 转为精简可读文本，移除脚本/样式/模板噪声并保留段落换行。
pub(crate) fn html_to_readable_text(html: &str) -> String {
    let stripped = remove_ignored_blocks(html);
    let mut out = String::with_capacity(stripped.len().min(32_768));
    let bytes = stripped.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'<' {
            let start = i + 1;
            let end = stripped[start..]
                .find('>')
                .map_or(bytes.len(), |p| start + p);
            let tag = stripped[start..end].trim();
            if breaks_line(tag) && !out.ends_with('\n') {
                out.push('\n');
            }
            i = (end + 1).min(bytes.len());
        } else {
            let next = stripped[i..].find('<').map_or(bytes.len(), |p| i + p);
            out.push_str(&stripped[i..next]);
            i = next;
        }
    }
    let decoded = decode_entities(&out);
    out.clear();
    for line in decoded.lines() {
        let mut words = line.split_whitespace();
        if let Some(first) = words.next() {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(first);
            for word in words {
                out.push(' ');
                out.push_str(word);
            }
        }
    }
    out
}

fn breaks_line(tag: &str) -> bool {
    let name = tag
        .trim_start_matches('/')
        .split(|c: char| c.is_ascii_whitespace() || c == '/')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(
        name.as_str(),
        "p" | "div"
            | "br"
            | "li"
            | "tr"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "section"
            | "article"
            | "pre"
            | "blockquote"
    )
}

/// 按字符数截断字符串并指明是否发生截断。
pub(crate) fn clip_chars(s: &str, max_chars: usize) -> (String, bool) {
    match s.char_indices().nth(max_chars) {
        Some((cut, _)) => (format!("{}…", &s[..cut]), true),
        None => (s.to_owned(), false),
    }
}

fn remove_ignored_blocks(html: &str) -> Cow<'_, str> {
    const BLOCKS: [(&str, &str); 5] = [
        ("<script", "</script>"),
        ("<style", "</style>"),
        ("<noscript", "</noscript>"),
        ("<svg", "</svg>"),
        ("<template", "</template>"),
    ];
    let mut out = String::new();
    let mut cursor = 0;
    let mut tags = html.match_indices('<').map(|(index, _)| index);
    while let Some(start) = tags.next() {
        let Some((_, close)) = BLOCKS.iter().find(|(open, _)| {
            html[start..]
                .get(..open.len())
                .is_some_and(|tag| tag.eq_ignore_ascii_case(open))
        }) else {
            continue;
        };
        out.push_str(&html[cursor..start]);
        let Some(end) = tags.find(|&pos| {
            html[pos..]
                .get(..close.len())
                .is_some_and(|tag| tag.eq_ignore_ascii_case(close))
        }) else {
            return Cow::Owned(out);
        };
        cursor = end + close.len();
    }
    if cursor == 0 {
        return Cow::Borrowed(html);
    }
    out.push_str(&html[cursor..]);
    Cow::Owned(out)
}

fn strip_tags(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for ch in s.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    decode_entities(&out)
}

fn decode_entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        rest = &rest[amp + 1..];
        let Some(semi) = rest.as_bytes().iter().take(11).position(|&b| b == b';') else {
            out.push('&');
            continue;
        };
        let ent = &rest[..semi];
        let decoded = match ent {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some(' '),
            _ if ent.starts_with("#x") || ent.starts_with("#X") => {
                u32::from_str_radix(&ent[2..], 16)
                    .ok()
                    .and_then(char::from_u32)
            }
            _ if ent.starts_with('#') => ent[1..].parse::<u32>().ok().and_then(char::from_u32),
            _ => None,
        };
        if let Some(ch) = decoded {
            out.push(ch);
            rest = &rest[semi + 1..];
        } else {
            out.push('&');
        }
    }
    out.push_str(rest);
    out
}

fn collapse_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}
