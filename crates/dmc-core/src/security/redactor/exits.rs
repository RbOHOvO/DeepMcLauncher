//! URL 代理账密脱敏、JSON 树转义前清洗与 64 KiB 单行预算流式脱敏（URL, JSON & bounded stream redaction）。
//!
//! 解决多 URL 最后一个 `@` 定位共享（C4）、JSON 字符串转义绕过精确词典匹配（A23）
//! 以及超长无换行日志流式读取的固定内存预算（B5）。

use std::io::{ErrorKind, Read, Write};
use std::sync::LazyLock;

use regex::{Captures, Regex};
use serde_json::{Map, Value};

use super::Redactor;
use crate::error::DmcResult;

/// Maximum bytes buffered for a single line during [`Redactor::redact_stream`] (64 KiB).
pub const MAX_STREAM_LINE_BYTES: usize = 64 * 1024;
const OVERSIZED_LINE_PLACEHOLDER: &[u8] = b"<REDACTED:oversized_line>";

static AUTHORITY_IN_TEXT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)([a-z][a-z0-9+.-]*://)([^/\s?#"\\']+)"#).expect("valid URL authority regex")
});

pub(super) fn redact_authority_userinfo(scheme_prefix: &str, authority: &str) -> Option<String> {
    let pos = authority.rfind('@')?;
    if &authority[..pos] == "<REDACTED:proxy_auth>" {
        return None;
    }
    Some(format!(
        "{scheme_prefix}<REDACTED:proxy_auth>{}",
        &authority[pos..]
    ))
}

/// Scrubs userinfo credentials in every `<scheme>://<authority>` URL inside `text`,
/// masking up to the last `@` in each authority so `@` inside passwords never leaks (INV-04, C4).
pub fn redact_urls_in_text(text: &str) -> String {
    AUTHORITY_IN_TEXT
        .replace_all(text, |m: &Captures<'_>| {
            redact_authority_userinfo(&m[1], &m[2]).unwrap_or_else(|| m[0].to_owned())
        })
        .into_owned()
}

/// Scrubs userinfo credentials from a single URL string up to the last `@` in its authority (C4).
pub fn redact_single_url(url: &str) -> String {
    let Some(scheme_sep) = url.find("://") else {
        return url.to_owned();
    };
    let authority_start = scheme_sep + 3;
    let rest = &url[authority_start..];
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    match redact_authority_userinfo(&url[..authority_start], authority) {
        Some(masked) => format!("{masked}{}", &rest[authority_end..]),
        None => url.to_owned(),
    }
}

impl Redactor {
    /// Recursively scrubs every string (and object key) in a [`serde_json::Value`] tree **before**
    /// JSON serialization so secrets containing quotes or backslashes cannot evade exact matching (A23).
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

    /// Serializes `value` into a compact JSON string after scrubbing all string values via [`Self::redact_json_value`].
    pub fn to_redacted_json_string<T: serde::Serialize>(&self, value: &T) -> DmcResult<String> {
        let mut tree = serde_json::to_value(value)?;
        self.redact_json_value(&mut tree);
        Ok(serde_json::to_string(&tree)?)
    }

    /// Alias for [`Self::redact_stream`] enforcing [`MAX_STREAM_LINE_BYTES`] per line (B5).
    pub fn redact_reader(&self, reader: impl Read, writer: impl Write) -> DmcResult<()> {
        self.redact_stream(reader, writer)
    }

    /// Replaces registered secrets across arbitrary read boundaries, then applies structural rules
    /// to lines within [`MAX_STREAM_LINE_BYTES`] (64 KiB). Lines exceeding 64 KiB without a newline
    /// emit `<REDACTED:oversized_line>` and drain safely until `\n` or EOF to prevent OOM and
    /// partial-secret boundary leaks (B5).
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
                            self.redact_structured(&String::from_utf8_lossy(&line))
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
                        self.redact_structured(&String::from_utf8_lossy(&line))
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
