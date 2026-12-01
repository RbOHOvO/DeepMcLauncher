//! Page complete redacted artifact lines as UTF-8 fragments while retaining the frozen line cursor.

use std::io::{self, Read, Seek, Write};

use dmc_core::security::RedactionExit;
use dmc_core::storage::ARTIFACT_MAX_TOTAL_BYTES;
use dmc_core::{AppCore, DmcError, DmcResult};
use serde_json::{json, Value};

use super::evidence_io::json_bytes;
use super::execute::{number, text};
use crate::image_store::SessionDir;

const SEGMENT_BYTES: usize = 1200;
const ROWS_BYTES: usize = 1664;

pub(super) async fn read(core: &AppCore, session: &str, args: &Value) -> DmcResult<Value> {
    let id = text(args, "artifact_id").to_owned();
    let valid = id
        .strip_prefix("art_")
        .is_some_and(|s| ulid::Ulid::from_string(s).is_ok_and(|parsed| parsed.to_string() == s));
    let denied = || DmcError::sandbox_violation("产物路径不属于当前会话。");
    if !valid || session.contains("..") {
        return Err(denied());
    }
    let root = core.paths()?.data_root.clone();
    let session = session.to_owned();
    let redactor = core.redactor().clone();
    let query = text(args, "query").trim().to_ascii_lowercase();
    let offset = number(args, "offset_line", 0);
    let limit = number(args, "limit_lines", 50).min(500);
    crate::blocking::run(move || {
        let dir = SessionDir::open(&root, &session, false).map_err(|_| denied())?;
        let mut file = dir.regular_file(&format!("{id}.txt")).map_err(|_| denied())?;
        let len = file.metadata()?.len();
        if len > ARTIFACT_MAX_TOTAL_BYTES {
            return Err(DmcError::invalid_params("产物超出存储上限。"));
        }
        // The normal path retains only the visible page and one streaming-redactor line.
        let mut page = Page::new(&query, offset, limit);
        let res = redactor.redact_reader((&mut file).take(len), &mut page);
        if page.oversized {
            // The streaming redactor masks entire oversized lines. Use its complete-document
            // operation for these legacy bodies so even a secret spanning a boundary stays masked.
            file.rewind()?;
            let mut original = String::new();
            file.take(len).read_to_string(&mut original)?;
            let safe = redactor.redact_for_exit_cow(RedactionExit::ToolResult, &original);
            page = Page::new(&query, offset, limit);
            for line in safe.lines() {
                page.line(line);
            }
        } else {
            res?;
        }
        let next = offset.saturating_add(page.lines.len());
        Ok(json!({
            "artifact_id": id, "offset_line":offset, "limit_lines":limit,
            "lines":page.lines, "line_positions":page.positions, "total_lines":page.segments,
            "has_more": next < page.segments, "next_offset_line":(next < page.segments).then_some(next),
        }))
    }).await
}

struct Page<'a> {
    query: &'a str,
    offset: usize,
    limit: usize,
    remaining: usize,
    physical: usize,
    segments: usize,
    lines: Vec<String>,
    positions: Vec<[usize; 2]>,
    oversized: bool,
}

impl<'a> Page<'a> {
    fn new(query: &'a str, offset: usize, limit: usize) -> Self {
        Self {
            query,
            offset,
            limit,
            remaining: ROWS_BYTES,
            physical: 0,
            segments: 0,
            lines: vec![],
            positions: vec![],
            oversized: false,
        }
    }

    fn line(&mut self, line: &str) {
        let physical = self.physical;
        self.physical += 1;
        if !self.query.is_empty() && !line.to_ascii_lowercase().contains(self.query) {
            return;
        }
        let mut start = 0;
        let mut offset_char = 0;
        let mut bytes = 0;
        for (char_index, (index, ch)) in line.char_indices().enumerate() {
            let width = match ch {
                '"' | '\\' | '\t' | '\r' | '\u{8}' | '\u{c}' => 2,
                '\0'..='\u{1f}' => 6,
                _ => ch.len_utf8(),
            };
            if bytes + width > SEGMENT_BYTES {
                self.segment(&line[start..index], physical, offset_char);
                start = index;
                offset_char = char_index;
                bytes = 0;
            }
            bytes += width;
        }
        self.segment(&line[start..], physical, offset_char);
    }

    fn segment(&mut self, fragment: &str, physical: usize, offset_char: usize) {
        let index = self.segments;
        self.segments += 1;
        if index < self.offset || self.lines.len() >= self.limit || self.remaining == 0 {
            return;
        }
        let text = if self.query.is_empty() || offset_char > 0 {
            fragment.to_owned()
        } else {
            format!("L{physical}: {fragment}")
        };
        let position = [physical, offset_char];
        let bytes = json_bytes(&text).expect("string JSON")
            + json_bytes(&position).expect("position JSON")
            + 2;
        if bytes > self.remaining {
            self.remaining = 0;
        } else {
            self.remaining -= bytes;
            self.lines.push(text);
            self.positions.push(position);
        }
    }
}

impl Write for Page<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes == b"<REDACTED:oversized_line>" {
            self.oversized = true;
            return Err(io::Error::other("long line requires complete redaction"));
        }
        let safe = std::str::from_utf8(bytes).map_err(io::Error::other)?;
        for line in safe.lines() {
            self.line(line);
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
#[path = "artifact_page_tests.rs"]
mod tests;
