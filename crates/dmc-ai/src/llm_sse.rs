//! 增量解析 OpenAI 兼容 SSE、思考标签和分段工具调用。

mod content;
mod nesting;
mod response;
#[cfg(test)]
mod tests;
mod usage;

use crate::sse_lines::SseLines;
use nesting::JsonNesting;
use std::collections::BTreeMap;
use usage::{extract_non_sse_json_error, finalize_tool_calls, CallParts, Frame};

use dmc_core::{DmcError, DmcResult};
use tokio_util::sync::CancellationToken;

const MAX_FRAME_BYTES: usize = 2 * 1024 * 1024;
const MAX_RESPONSE_BYTES: usize = 32 * 1024 * 1024;
const MAX_RAW_PREFIX_BYTES: usize = 2 * 1024;

pub use response::{StreamDelta, StreamResponse, StreamToolCall};

/// 对任意字节切分增量解析的 SSE 状态机。
#[derive(Default)]
pub struct SseParser {
    cancel: CancellationToken,
    lines: SseLines,
    event: Vec<u8>,
    nesting: JsonNesting,
    pending_tag: String,
    tagged_reasoning: bool,
    calls: BTreeMap<usize, CallParts>,
    response: StreamResponse,
    done: bool,
    saw_data_line: bool,
    raw_prefix: Vec<u8>,
    consumed: usize,
    #[cfg(test)]
    parse_attempts: usize,
}

impl SseParser {
    /// 创建单回复解析器，绑定取消令牌。
    pub fn new(cancel: CancellationToken) -> Self {
        Self {
            cancel,
            ..Self::default()
        }
    }

    /// 接收任意字节分片并返回新增正文或思考段。
    pub fn feed(&mut self, bytes: &[u8]) -> DmcResult<Vec<StreamDelta>> {
        let mut deltas = Vec::new();
        self.feed_into(bytes, &mut deltas)?;
        Ok(deltas)
    }

    /// 将新增正文或思考段写入调用方复用的缓冲区，降低流式分片分配频次。
    pub(crate) fn feed_into(
        &mut self,
        bytes: &[u8],
        deltas: &mut Vec<StreamDelta>,
    ) -> DmcResult<()> {
        self.check_cancel()?;
        if self.done {
            return Ok(());
        }
        self.consumed = self.consumed.saturating_add(bytes.len());
        if self.consumed > MAX_RESPONSE_BYTES {
            return Err(DmcError::network("模型流式响应超过体积上限"));
        }
        if !self.saw_data_line && self.raw_prefix.len() < MAX_RAW_PREFIX_BYTES {
            let take = (MAX_RAW_PREFIX_BYTES - self.raw_prefix.len()).min(bytes.len());
            self.raw_prefix.extend_from_slice(&bytes[..take]);
        }
        let mut remaining = bytes;
        while !remaining.is_empty() && !self.done {
            let Some(line) = self.lines.next(&mut remaining, MAX_FRAME_BYTES)? else {
                break;
            };
            self.accept_line(&line, self.lines.blank_follows(remaining), deltas)?;
        }
        Ok(())
    }

    /// 是否收到显式的流式结束标记。
    pub fn is_done(&self) -> bool {
        self.done
    }

    /// 完结流，验证工具调用完整性并返回剩余增量。
    pub fn finish(mut self) -> DmcResult<(StreamResponse, Vec<StreamDelta>)> {
        self.check_cancel()?;
        let mut tail = Vec::new();
        let line = std::mem::take(&mut self.lines).tail();
        if !line.is_empty() {
            self.accept_line(&line, true, &mut tail)?;
        }
        self.dispatch(&mut tail)?;
        if !self.done && self.response.finish_reason.is_none() {
            if !self.saw_data_line {
                if let Some(detail) = extract_non_sse_json_error(&self.raw_prefix) {
                    return Err(DmcError::network(detail));
                }
            }
            return Err(DmcError::network("模型流式响应提前断开"));
        }
        let text = std::mem::take(&mut self.pending_tag);
        self.emit(text, self.tagged_reasoning, &mut tail);
        if !self.calls.is_empty()
            && matches!(
                self.response.finish_reason.as_deref(),
                Some(reason) if !matches!(reason, "tool_calls" | "stop" | "tool_use" | "function_call")
            )
        {
            return Err(DmcError::network("模型在完成工具调用前停止"));
        }
        self.response.tool_calls = finalize_tool_calls(self.calls)?;
        if let Some((_, marker)) = self.response.incomplete_text() {
            self.response.text.push_str(marker);
            tail.push(StreamDelta::Text(marker.into()));
        }
        Ok((self.response, tail))
    }

    fn accept_line(
        &mut self,
        line: &[u8],
        boundary: bool,
        out: &mut Vec<StreamDelta>,
    ) -> DmcResult<()> {
        if line.is_empty() {
            return self.dispatch(out);
        }
        let Some(data) = line.strip_prefix(b"data:") else {
            return Ok(());
        };
        if !self.saw_data_line {
            self.saw_data_line = true;
            self.raw_prefix.clear();
        }
        let data = data.strip_prefix(b" ").unwrap_or(data);
        if self.event.len() + data.len() + 1 > MAX_FRAME_BYTES {
            return Err(DmcError::network("模型流式事件超过体积上限"));
        }
        if !self.nesting.started() && data.trim_ascii() == b"[DONE]" {
            self.event.clear();
            self.done = true;
            return Ok(());
        }
        if self.event.is_empty() {
            return self.start_frame(data, boundary, out);
        }
        self.event.push(b'\n');
        self.nesting.scan(b"\n");
        self.event.extend_from_slice(data);
        if boundary {
            return self.dispatch(out);
        }
        if self.nesting.scan(data) {
            if let Ok(frame) = self.parse_frame() {
                self.event.clear();
                self.nesting = JsonNesting::default();
                self.apply(frame, out)?;
            }
        }
        Ok(())
    }

    fn start_frame(
        &mut self,
        data: &[u8],
        boundary: bool,
        out: &mut Vec<StreamDelta>,
    ) -> DmcResult<()> {
        if boundary {
            if !data.trim_ascii().is_empty() {
                let frame = self
                    .parse_slice(data)
                    .map_err(|_| DmcError::network("模型流式事件不是合法的响应 JSON"))?;
                self.apply(frame, out)?;
            }
            self.nesting = JsonNesting::default();
            return Ok(());
        }
        // 无空行边界但单行已闭合 JSON 时直接借用解析，避免拷贝至 `self.event`。
        if self.nesting.scan(data) {
            if let Ok(frame) = self.parse_slice(data) {
                self.nesting = JsonNesting::default();
                return self.apply(frame, out);
            }
        }
        self.event.extend_from_slice(data);
        Ok(())
    }

    fn dispatch(&mut self, out: &mut Vec<StreamDelta>) -> DmcResult<()> {
        if !self.event.trim_ascii().is_empty() {
            let frame = self
                .parse_frame()
                .map_err(|_| DmcError::network("模型流式事件不是合法的响应 JSON"))?;
            self.apply(frame, out)?;
        }
        self.event.clear();
        self.nesting = JsonNesting::default();
        Ok(())
    }

    fn parse_frame(&mut self) -> serde_json::Result<Frame> {
        #[cfg(test)]
        {
            self.parse_attempts += 1;
        }
        serde_json::from_slice(&self.event)
    }

    fn parse_slice(&mut self, slice: &[u8]) -> serde_json::Result<Frame> {
        #[cfg(test)]
        {
            self.parse_attempts += 1;
        }
        serde_json::from_slice(slice)
    }

    fn check_cancel(&self) -> DmcResult<()> {
        if self.cancel.is_cancelled() {
            return Err(DmcError::cancelled("已取消模型生成"));
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn event_capacity(&self) -> usize {
        self.event.capacity()
    }
}
