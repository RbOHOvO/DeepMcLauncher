//! 将已解析的模型帧累积为正文、思考段与按序拼接的工具调用。

use dmc_core::{DmcError, DmcResult};

use super::usage::{append_dedup_piece, append_piece, format_stream_error, Delta, Frame};
use super::{SseParser, StreamDelta};

impl SseParser {
    pub(super) fn apply(&mut self, frame: Frame, out: &mut Vec<StreamDelta>) -> DmcResult<()> {
        if let Some(err) = frame.error {
            return Err(DmcError::network(format_stream_error(&err)));
        }
        if let Some(usage) = frame.usage {
            self.response.usage = Some(usage.into());
        }
        for choice in frame.choices.into_iter() {
            if let Some(reason) = choice.finish_reason.filter(|r| !r.is_empty()) {
                self.response.finish_reason = Some(reason);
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
                self.accept_content(content, out);
            }
            for part in tool_calls.into_iter().flatten() {
                let call = self.calls.entry(part.index).or_default();
                append_dedup_piece(&mut call.id, part.id);
                if let Some(function) = part.function {
                    append_dedup_piece(&mut call.name, function.name);
                    append_piece(&mut call.arguments, function.arguments);
                }
            }
        }
        Ok(())
    }

    fn accept_content(&mut self, content: String, out: &mut Vec<StreamDelta>) {
        // 高频无标签快路径：直接转移所有权，零额外堆分配与拷贝。
        if self.pending_tag.is_empty() && !content.as_bytes().contains(&b'<') {
            self.emit(content, self.tagged_reasoning, out);
            return;
        }
        let buffer = if self.pending_tag.is_empty() {
            content
        } else {
            let mut buf = std::mem::take(&mut self.pending_tag);
            buf.push_str(&content);
            buf
        };
        let mut rest = buffer.as_str();
        let mut matched_any = false;
        loop {
            let tag = if self.tagged_reasoning {
                "</think>"
            } else {
                "<think>"
            };
            if let Some((before, after)) = rest.split_once(tag) {
                matched_any = true;
                self.emit(before.to_owned(), self.tagged_reasoning, out);
                self.tagged_reasoning = !self.tagged_reasoning;
                rest = after;
            } else {
                let keep = (1..tag.len())
                    .rev()
                    .find(|len| rest.ends_with(&tag[..*len]))
                    .unwrap_or(0);
                if !matched_any && keep == 0 {
                    self.emit(buffer, self.tagged_reasoning, out);
                } else {
                    let (complete, pending) = rest.split_at(rest.len() - keep);
                    self.pending_tag.push_str(pending);
                    self.emit(complete.to_owned(), self.tagged_reasoning, out);
                }
                break;
            }
        }
    }

    pub(super) fn emit(&mut self, text: String, reasoning: bool, out: &mut Vec<StreamDelta>) {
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
}
