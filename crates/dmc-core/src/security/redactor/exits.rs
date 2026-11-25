//! URL 代理账密结构化遮蔽、JSON 树序列化前清洗与 64 KiB 单行预算流式脱敏。
//!
//! 统一处理多 URL 最后一个 `@` 定位（含 `@` 密码零泄露）、JSON 引号/反斜杠转义前原文匹配，
//! 以及无换行巨型日志流式脱敏的固定内存上限与防半截秘密泄露。

use std::borrow::Cow;
use std::io::{ErrorKind, Read, Write};
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value};

use super::Redactor;
use crate::error::DmcResult;

/// 流式脱敏单行缓冲上限（64 KiB）；超过此长度仍未遇换行的超长行将整行替换为 `<REDACTED:oversized_line>`。
pub const MAX_STREAM_LINE_BYTES: usize = 64 * 1024;
const OVERSIZED_LINE_PLACEHOLDER: &[u8] = b"<REDACTED:oversized_line>";

// 注意：不排除 `<` 与 `>`，保证阶段一词典已替换出的 `<REDACTED:...>` 位于 URL 用户名/密码内时仍能完整跨过并合并为 `<REDACTED:proxy_auth>`。
static AUTHORITY_IN_TEXT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)([a-z][a-z0-9+.-]*://)([^/\s?#"\\']+)"#).expect("valid URL authority regex")
});

fn userinfo_len(authority: &str) -> Option<usize> {
    let pos = authority.rfind('@')?;
    (&authority[..pos] != "<REDACTED:proxy_auth>").then_some(pos)
}

/// 仅当 URL 的 authority 存在未遮蔽账密时构造替换结果。
pub(super) fn redact_urls_cow(text: &str) -> Cow<'_, str> {
    if !text.contains('@') || !text.contains("://") {
        return Cow::Borrowed(text);
    }
    let spans = AUTHORITY_IN_TEXT.find_iter(text).filter_map(|m| {
        let (_, authority) = m.as_str().split_once("://")?;
        let start = m.end() - authority.len();
        Some((
            start..start + userinfo_len(authority)?,
            "<REDACTED:proxy_auth>",
        ))
    });
    super::rules::replace_ranges(text, spans)
}

/// 扫描任意文本中的所有 `<scheme>://<authority>` URL，按最后一个 `@` 遮蔽账密。
pub fn redact_urls_in_text(text: &str) -> String {
    redact_urls_cow(text).into_owned()
}

/// 对单条独立 URL 字符串按 authority 最后一个 `@` 遮蔽内嵌账密（幂等）。
pub fn redact_single_url(url: &str) -> String {
    let Some((_, rest)) = url.split_once("://") else {
        return url.to_owned();
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    let Some(len) = userinfo_len(authority) else {
        return url.to_owned();
    };
    let start = url.len() - rest.len();
    format!(
        "{}<REDACTED:proxy_auth>{}",
        &url[..start],
        &url[start + len..]
    )
}

impl Redactor {
    /// 在 JSON 序列化之前递归清洗 `serde_json::Value` 树中的全部字符串值与键，
    /// 防止含双引号或反斜杠的秘密在转义成 `\"` / `\\` 后绕过词典精确匹配。
    pub fn redact_json_value(&self, value: &mut Value) {
        match value {
            Value::String(text) => {
                *text = self.redact_line(text);
            }
            Value::Array(items) => {
                for item in items {
                    self.redact_json_value(item);
                }
            }
            Value::Object(map) => {
                for entry in map.values_mut() {
                    self.redact_json_value(entry);
                }
                let keys_need_rewrite = map.keys().any(|k| self.redact_line(k) != *k);
                if keys_need_rewrite {
                    let old = std::mem::take(map);
                    let mut rebuilt = Map::with_capacity(old.len());
                    for (k, v) in old {
                        rebuilt.insert(self.redact_line(&k), v);
                    }
                    *map = rebuilt;
                }
            }
            Value::Null | Value::Bool(_) | Value::Number(_) => {}
        }
    }

    /// 先通过 `redact_json_value` 递归清洗字符串值与键，再序列化为紧凑 JSON 字符串。
    pub fn to_redacted_json_string<T: serde::Serialize>(&self, value: &T) -> DmcResult<String> {
        let mut tree = serde_json::to_value(value)?;
        self.redact_json_value(&mut tree);
        Ok(serde_json::to_string(&tree)?)
    }

    /// `redact_stream` 的语义别名：对任意字节读取流执行带 64 KiB 单行安全预算的流式脱敏。
    pub fn redact_reader(&self, reader: impl Read, writer: impl Write) -> DmcResult<()> {
        self.redact_stream(reader, writer)
    }

    /// 跨分块边界流式替换已登记秘密，并对 `MAX_STREAM_LINE_BYTES`（64 KiB）以内的完整行执行结构化脱敏；
    /// 若单行超过 64 KiB 仍未换行，则整行替换为 `<REDACTED:oversized_line>` 并排空至行尾，兼顾恒定内存与零半截秘密泄露。
    pub fn redact_stream(&self, mut reader: impl Read, mut writer: impl Write) -> DmcResult<()> {
        let mut chunk = [0_u8; 8192];
        let mut pending = Vec::new();
        let mut registered = Vec::new();
        let mut line = Vec::new();
        let mut discarding_oversized = false;
        let mut prev_oversized_byte: Option<u8> = None;

        loop {
            let count = match reader.read(&mut chunk) {
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                result => result?,
            };
            pending.extend_from_slice(&chunk[..count]);
            registered.clear();
            let consumed = self.dictionary.read().unwrap().replace_prefix(
                &pending,
                count == 0,
                &mut registered,
            );
            pending.drain(..consumed);

            for piece in registered.split_inclusive(|&b| b == b'\n') {
                let ended_newline = piece.ends_with(b"\n");
                if discarding_oversized {
                    if ended_newline {
                        let crlf = piece.ends_with(b"\r\n")
                            || (piece == b"\n" && prev_oversized_byte == Some(b'\r'));
                        write_oversized_marker(&mut writer, Some(crlf))?;
                        discarding_oversized = false;
                        prev_oversized_byte = None;
                    } else if let Some(&last) = piece.last() {
                        prev_oversized_byte = Some(last);
                    }
                    continue;
                }

                if line.len() + piece.len() > MAX_STREAM_LINE_BYTES {
                    let line_ended_cr = line.last() == Some(&b'\r');
                    line.clear();
                    if ended_newline {
                        let crlf = piece.ends_with(b"\r\n") || (piece == b"\n" && line_ended_cr);
                        write_oversized_marker(&mut writer, Some(crlf))?;
                        discarding_oversized = false;
                        prev_oversized_byte = None;
                    } else {
                        discarding_oversized = true;
                        prev_oversized_byte = piece.last().copied();
                    }
                } else {
                    line.extend_from_slice(piece);
                    if ended_newline {
                        writer.write_all(
                            self.redact_structured(String::from_utf8_lossy(&line))
                                .as_bytes(),
                        )?;
                        line.clear();
                    }
                }
            }

            if count == 0 {
                if discarding_oversized {
                    write_oversized_marker(&mut writer, None)?;
                } else if !line.is_empty() {
                    writer.write_all(
                        self.redact_structured(String::from_utf8_lossy(&line))
                            .as_bytes(),
                    )?;
                }
                return Ok(());
            }
        }
    }
}

fn write_oversized_marker(writer: &mut impl Write, crlf: Option<bool>) -> DmcResult<()> {
    writer.write_all(OVERSIZED_LINE_PLACEHOLDER)?;
    match crlf {
        Some(true) => writer.write_all(b"\r\n")?,
        Some(false) => writer.write_all(b"\n")?,
        None => {}
    }
    Ok(())
}
