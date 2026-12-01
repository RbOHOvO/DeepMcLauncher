//! CLI 客户端增量解析本机 API `/v1/events` SSE 数据帧辅助。

use dmc_core::{DmcError, DmcResult};
use serde_json::Value;

const MAX_EVENT_BYTES: usize = 16 * 1024 * 1024;

#[derive(Default)]
pub(super) struct SseFrame {
    line: Vec<u8>,
    data: Vec<u8>,
}

impl SseFrame {
    pub(super) fn push(&mut self, segment: &[u8]) -> DmcResult<Option<Value>> {
        if self.line.len() + self.data.len() + segment.len() > MAX_EVENT_BYTES {
            return Err(DmcError::network("SSE 事件帧超过客户端大小限制。"));
        }
        let line = if self.line.is_empty() && segment.ends_with(b"\n") {
            let trimmed = &segment[..segment.len() - 1];
            trimmed.strip_suffix(b"\r").unwrap_or(trimmed)
        } else {
            self.line.extend_from_slice(segment);
            if !segment.ends_with(b"\n") {
                return Ok(None);
            }
            let trimmed = &self.line[..self.line.len() - 1];
            trimmed.strip_suffix(b"\r").unwrap_or(trimmed)
        };
        let event = if line.is_empty() && !self.data.is_empty() {
            let parsed = serde_json::from_slice(&self.data)
                .map_err(|_| DmcError::network("SSE 数据不是有效 JSON。"));
            self.data.clear();
            Some(parsed?)
        } else {
            if let Some(data) = line.strip_prefix(b"data:") {
                self.data
                    .extend_from_slice(data.strip_prefix(b" ").unwrap_or(data));
                self.data.push(b'\n');
            }
            None
        };
        self.line.clear();
        Ok(event)
    }
}
