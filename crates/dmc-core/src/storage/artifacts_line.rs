//! 产物分页的单行读取及长度上限。

use std::fs::File;
use std::io::{self, BufRead, BufReader};

use super::{
    ArtifactPage, ARTIFACT_MAX_LINE_BYTES, ARTIFACT_MAX_PAGE_BYTES, MAX_PAGE_LINES,
    TRUNCATED_SUFFIX,
};
use crate::{DmcError, DmcResult};

/// 流式分页扫描产物文件，支持可选大小写不敏感关键词过滤及 32 KiB 单页上限。
pub(super) fn scan_artifact_page(
    file: File,
    artifact_id: &str,
    offset_line: usize,
    limit_lines: usize,
    query: Option<&str>,
) -> DmcResult<ArtifactPage> {
    let limit_lines = limit_lines.min(MAX_PAGE_LINES);
    let end = offset_line.saturating_add(limit_lines);
    let needle = query
        .map(str::trim)
        .filter(|q| !q.is_empty())
        .map(str::to_ascii_lowercase);
    let mut page = ArtifactPage {
        artifact_id: artifact_id.into(),
        offset_line,
        limit_lines,
        total_lines: 0,
        has_more: false,
        lines: Vec::new(),
    };
    let (mut reader, mut buf) = (
        BufReader::new(file),
        Vec::with_capacity(ARTIFACT_MAX_LINE_BYTES + 1),
    );
    let (mut page_bytes, mut budget_full, mut raw_line_no) = (0usize, false, 0usize);
    while let Some(maybe_line) = read_bounded_line(
        &mut reader,
        needle.is_some() || ((offset_line..end).contains(&page.total_lines) && !budget_full),
        &mut buf,
    )? {
        let line_no = raw_line_no;
        raw_line_no += 1;
        if let Some(ref needle_low) = needle {
            let Some(text) = maybe_line else {
                continue;
            };
            if !text.to_ascii_lowercase().contains(needle_low) {
                continue;
            }
            if (offset_line..end).contains(&page.total_lines) && !budget_full {
                push_page_line(
                    &mut page.lines,
                    format!("L{line_no}: {text}"),
                    &mut page_bytes,
                    &mut budget_full,
                );
            }
            page.total_lines += 1;
            continue;
        }
        if let Some(text) = maybe_line {
            push_page_line(&mut page.lines, text, &mut page_bytes, &mut budget_full);
        }
        page.total_lines += 1;
    }
    page.has_more = offset_line.saturating_add(page.lines.len()) < page.total_lines;
    Ok(page)
}

/// 按单页 32 KiB 字节上限向结果页追加文本行。
fn push_page_line(
    lines: &mut Vec<String>,
    text: String,
    page_bytes: &mut usize,
    budget_full: &mut bool,
) {
    if !lines.is_empty() && page_bytes.saturating_add(text.len()) > ARTIFACT_MAX_PAGE_BYTES {
        *budget_full = true;
    } else {
        *page_bytes = page_bytes.saturating_add(text.len());
        *budget_full = *page_bytes >= ARTIFACT_MAX_PAGE_BYTES;
        lines.push(text);
    }
}

/// 消费一行并按 UTF-8 边界截断需要返回的文本。
pub(super) fn read_bounded_line(
    reader: &mut impl BufRead,
    capture: bool,
    buf: &mut Vec<u8>,
) -> DmcResult<Option<Option<String>>> {
    buf.clear();
    let (mut any, mut truncated) = (false, false);
    loop {
        let chunk = match reader.fill_buf() {
            Ok([]) if !any => return Ok(None),
            Ok([]) => break,
            Ok(chunk) => chunk,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err.into()),
        };
        any = true;
        let nl = chunk.iter().position(|&b| b == b'\n');
        let span = nl.unwrap_or(chunk.len());
        if capture && !truncated {
            let take = span.min((ARTIFACT_MAX_LINE_BYTES + 1).saturating_sub(buf.len()));
            buf.extend_from_slice(&chunk[..take]);
            truncated = buf.len() > ARTIFACT_MAX_LINE_BYTES;
        }
        let consumed = nl.map_or(chunk.len(), |i| i + 1);
        let done = nl.is_some();
        reader.consume(consumed);
        if done {
            break;
        }
    }
    if !capture {
        return Ok(Some(None));
    }
    let invalid = || DmcError::invalid_params("产物文本必须为 UTF-8。");
    if !truncated {
        if buf.last() == Some(&b'\r') {
            buf.pop();
        }
        return Ok(Some(Some(
            std::str::from_utf8(buf).map_err(|_| invalid())?.to_owned(),
        )));
    }
    let head = &buf[..ARTIFACT_MAX_LINE_BYTES];
    let prefix = match std::str::from_utf8(head) {
        Ok(valid) => valid,
        Err(e) if e.error_len().is_none() => {
            std::str::from_utf8(&head[..e.valid_up_to()]).map_err(|_| invalid())?
        }
        Err(_) => return Err(invalid()),
    };
    Ok(Some(Some(format!("{prefix}{TRUNCATED_SUFFIX}"))))
}
