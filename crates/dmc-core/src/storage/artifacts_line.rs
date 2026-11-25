//! 产物分页的单行读取及长度上限。

use super::{ARTIFACT_MAX_LINE_BYTES, TRUNCATED_SUFFIX};
use crate::{DmcError, DmcResult};
use std::io::{self, BufRead};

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
