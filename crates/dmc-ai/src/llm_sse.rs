//! 增量解析 OpenAI 兼容 SSE、思考标签和分段工具调用。

mod nesting;
#[cfg(test)]
mod tests;
mod usage;

use nesting::JsonNesting;
use std::collections::BTreeMap;
use usage::ProviderUsage;

use dmc_core::{DmcError, DmcResult};
use serde::Deserialize;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::llm::UsageStats;

const MAX_FRAME_BYTES: usize = 2 * 1024 * 1024;
const MAX_RESPONSE_BYTES: usize = 32 * 1024 * 1024;

/// 解析后的原始内容增量。经脱敏后才可对外发布。
#[derive(Debug, PartialEq, Eq)]
pub enum StreamDelta {
    /// 正文片段。
    Text(String),
    /// 思考片段。
    Reasoning(String),
}

/// 可供下一步校验的完整工具调用。
#[derive(Debug, PartialEq, Eq)]
pub struct StreamToolCall {
    /// 供应商提供的原批次下标。
    pub index: usize,
    /// 供应商调用 ID。
    pub id: String,
    /// OpenAI 编码后的工具名。
    pub name: String,
    /// 解析为 JSON 对象的参数。
    pub arguments: Value,
}

/// 完整的单候选流式回复。工具参数在执行前仍需校验。
#[derive(Debug, Default, PartialEq, Eq)]
pub struct StreamResponse {
    /// 回复正文。
    pub text: String,
    /// 结构化或标签形式的思考。
    pub reasoning_content: String,
    /// 按原下标排列的工具调用。
    pub tool_calls: Vec<StreamToolCall>,
    /// 最后一帧提供的完整用量。
    pub usage: Option<UsageStats>,
    /// 供应商结束原因。
    pub finish_reason: Option<String>,
}

/// 对任意字节切分增量解析的 SSE 状态机。
pub struct SseParser {
    cancel: CancellationToken,
    line: Vec<u8>,
    event: Vec<u8>,
    nesting: JsonNesting,
    pending_tag: String,
    tagged_reasoning: bool,
    calls: BTreeMap<usize, CallParts>,
    response: StreamResponse,
    done: bool,
    consumed: usize,
    #[cfg(test)]
    parse_attempts: usize,
}

impl SseParser {
    /// 创建单回复解析器，绑定取消令牌。
    pub fn new(cancel: CancellationToken) -> Self {
        Self {
            cancel,
            line: Vec::new(),
            event: Vec::new(),
            nesting: JsonNesting::default(),
            pending_tag: String::new(),
            tagged_reasoning: false,
            calls: BTreeMap::new(),
            response: StreamResponse::default(),
            done: false,
            consumed: 0,
            #[cfg(test)]
            parse_attempts: 0,
        }
    }

    /// 接收任意字节分片并返回新增正文或思考段。
    pub fn feed(&mut self, bytes: &[u8]) -> DmcResult<Vec<StreamDelta>> {
        self.check_cancel()?;
        let mut deltas = Vec::new();
        if self.done {
            return Ok(deltas);
        }
        self.consumed = self.consumed.saturating_add(bytes.len());
        if self.consumed > MAX_RESPONSE_BYTES {
            return Err(DmcError::network("模型流式响应超过体积上限"));
        }
        let mut remaining = bytes;
        for part in bytes.split_inclusive(|byte| *byte == b'\n') {
            if self.line.len() + part.len() > MAX_FRAME_BYTES {
                return Err(DmcError::network("模型流式响应单行超过体积上限"));
            }
            remaining = &remaining[part.len()..];
            self.line.extend_from_slice(part);
            if part.ends_with(b"\n") {
                let mut line = std::mem::take(&mut self.line);
                line.pop();
                if line.ends_with(b"\r") {
                    line.pop();
                }
                let boundary = remaining.starts_with(b"\n") || remaining.starts_with(b"\r\n");
                self.accept_line(&line, boundary, &mut deltas)?;
                line.clear();
                self.line = line;
            }
            if self.done {
                break;
            }
        }
        Ok(deltas)
    }

    /// 是否收到显式的流式结束标记。
    pub fn is_done(&self) -> bool {
        self.done
    }

    /// 完结流，验证工具调用完整性并返回剩余增量。
    pub fn finish(mut self) -> DmcResult<(StreamResponse, Vec<StreamDelta>)> {
        self.check_cancel()?;
        let mut tail = Vec::new();
        if !self.line.is_empty() {
            let line = std::mem::take(&mut self.line);
            self.accept_line(&line, true, &mut tail)?;
        }
        self.dispatch(&mut tail)?;
        if !self.done && self.response.finish_reason.is_none() {
            return Err(DmcError::network("模型流式响应提前断开"));
        }
        let text = std::mem::take(&mut self.pending_tag);
        self.emit(text, self.tagged_reasoning, &mut tail);
        if !self.calls.is_empty()
            && matches!(
                self.response.finish_reason.as_deref(),
                Some(reason) if !matches!(reason, "tool_calls" | "stop")
            )
        {
            return Err(DmcError::network("模型在完成工具调用前停止"));
        }
        let mut ids = std::collections::BTreeSet::new();
        for (index, call) in self.calls {
            if index != self.response.tool_calls.len()
                || call.id.is_empty()
                || !ids.insert(call.id.clone())
                || call.name.is_empty()
                || !call
                    .name
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
            {
                return Err(DmcError::network("模型返回重复或不完整的工具调用"));
            }
            let arguments: Value = serde_json::from_str(&call.arguments)
                .map_err(|_| DmcError::network("模型工具参数不是完整的 JSON"))?;
            if !arguments.is_object() {
                return Err(DmcError::network("模型工具参数必须为 JSON 对象"));
            }
            self.response.tool_calls.push(StreamToolCall {
                index,
                id: call.id,
                name: call.name,
                arguments,
            });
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
        let data = data.strip_prefix(b" ").unwrap_or(data);
        if self.event.len() + data.len() + 1 > MAX_FRAME_BYTES {
            return Err(DmcError::network("模型流式事件超过体积上限"));
        }
        if !self.nesting.started() && data.trim_ascii() == b"[DONE]" {
            self.event.clear();
            self.done = true;
            return Ok(());
        }
        if !self.event.is_empty() {
            self.event.push(b'\n');
            self.nesting.scan(b"\n");
        }
        self.event.extend_from_slice(data);
        // 已看到帧分隔空行时，单行 JSON 仍直接解析；否则仅扫描新字节。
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

    fn apply(&mut self, frame: Frame, out: &mut Vec<StreamDelta>) -> DmcResult<()> {
        if frame.error.is_some() {
            return Err(DmcError::network("模型供应商返回流式错误"));
        }
        if let Some(usage) = frame.usage {
            self.response.usage = Some(usage.into());
        }
        for choice in frame.choices.into_iter().filter(|choice| choice.index == 0) {
            if choice.finish_reason.is_some() {
                self.response.finish_reason = choice.finish_reason;
            }
            let Delta {
                content,
                reasoning_content,
                tool_calls,
            } = choice.delta.unwrap_or_default();
            if let Some(reasoning) = reasoning_content {
                self.emit(reasoning, true, out);
            }
            if let Some(content) = content {
                self.accept_content(&content, out);
            }
            for part in tool_calls.into_iter().flatten() {
                let call = self.calls.entry(part.index).or_default();
                if let Some(id) = part.id {
                    call.id.push_str(&id);
                }
                if let Some(function) = part.function {
                    if let Some(name) = function.name {
                        call.name.push_str(&name);
                    }
                    if let Some(arguments) = function.arguments {
                        call.arguments.push_str(&arguments);
                    }
                }
            }
        }
        Ok(())
    }

    fn accept_content(&mut self, content: &str, out: &mut Vec<StreamDelta>) {
        let mut buffer = std::mem::take(&mut self.pending_tag);
        buffer.push_str(content);
        let mut rest = buffer.as_str();
        loop {
            let tag = if self.tagged_reasoning {
                "</think>"
            } else {
                "<think>"
            };
            if let Some((before, after)) = rest.split_once(tag) {
                self.emit(before.to_owned(), self.tagged_reasoning, out);
                self.tagged_reasoning = !self.tagged_reasoning;
                rest = after;
            } else {
                let keep = (1..tag.len())
                    .rev()
                    .find(|len| rest.ends_with(&tag[..*len]))
                    .unwrap_or(0);
                let (complete, pending) = rest.split_at(rest.len() - keep);
                self.pending_tag.push_str(pending);
                self.emit(complete.to_owned(), self.tagged_reasoning, out);
                break;
            }
        }
    }

    fn emit(&mut self, text: String, reasoning: bool, out: &mut Vec<StreamDelta>) {
        if !text.is_empty() {
            if reasoning {
                self.response.reasoning_content.push_str(&text);
                out.push(StreamDelta::Reasoning(text));
            } else {
                self.response.text.push_str(&text);
                out.push(StreamDelta::Text(text));
            }
        }
    }

    fn check_cancel(&self) -> DmcResult<()> {
        if self.cancel.is_cancelled() {
            return Err(DmcError::cancelled("已取消模型生成"));
        }
        Ok(())
    }
}

#[derive(Default)]
struct CallParts {
    id: String,
    name: String,
    arguments: String,
}

#[derive(Deserialize)]
struct Frame {
    #[serde(default)]
    choices: Vec<Choice>,
    usage: Option<ProviderUsage>,
    error: Option<Value>,
}

#[derive(Deserialize)]
struct Choice {
    #[serde(default)]
    index: usize,
    delta: Option<Delta>,
    finish_reason: Option<String>,
}

#[derive(Default, Deserialize)]
struct Delta {
    content: Option<String>,
    reasoning_content: Option<String>,
    tool_calls: Option<Vec<CallDelta>>,
}

#[derive(Deserialize)]
struct CallDelta {
    index: usize,
    id: Option<String>,
    function: Option<FunctionDelta>,
}

#[derive(Deserialize)]
struct FunctionDelta {
    name: Option<String>,
    arguments: Option<String>,
}
