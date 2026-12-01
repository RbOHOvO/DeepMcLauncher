//! 从闭合日记批次构造只追加的模型消息。

use std::borrow::Cow;
use std::collections::BTreeMap;

use dmc_core::security::{RedactionExit, Redactor};
use dmc_core::DmcResult;
use serde_json::{json, Value};

mod batch;
mod tool_content;
use tool_content::{fallback_tool_name, serialize_redacted_canonical};

use super::message;
use crate::diary::{DiaryEvent, ToolResultStatus};
use crate::tools::FrozenTools;

#[derive(Default)]
struct AssistantDraft {
    text: Option<String>,
    reasoning: Option<String>,
    unsafe_reasoning: bool,
    require_reasoning: bool,
    goal_call_indices: Vec<usize>,
    provider_ids: Vec<Option<String>>,
    goal_progress: Option<String>,
    calls: BTreeMap<usize, Value>,
    results: BTreeMap<usize, Value>,
}

impl AssistantDraft {
    fn is_empty(&self) -> bool {
        self.text.is_none()
            && self.reasoning.is_none()
            && !self.unsafe_reasoning
            && self.calls.is_empty()
    }
}

#[derive(Default)]
/// 正在组装的完整提示尾部。
pub(super) struct ReplayTail {
    prefix: usize,
    pending_preset: Option<(String, String)>,
    /// 已闭合并可发送的消息。
    pub(super) messages: Vec<Value>,
    draft: AssistantDraft,
    user_goal: Option<String>,
    /// 是否以脱敏摘要替代不兼容的思考批次。
    pub(super) reset: bool,
    last_progress: Option<String>,
    /// 末尾刚刚写入了无思考链工具摘要（纯 `assistant` 消息），在续发模型请求或新 `assistant` 批次前必须补 `user` 衔接。
    needs_user_continuation: bool,
}

const TOOL_SUMMARY_CONTINUATION_PROMPT: &str = "请基于以上工具结果继续完成当前请求。";

impl ReplayTail {
    /// 从冻结前缀开始组装消息。
    pub(super) fn new(messages: Vec<Value>) -> Self {
        Self {
            prefix: messages.len(),
            messages,
            ..Self::default()
        }
    }

    /// 将额外目标说明置于闭合历史之后；若末尾已是 `user` 消息则合并以杜绝连续 `user` 角色。
    pub(super) fn append_goal_progress(&mut self, progress: &str) {
        if self.last_progress.as_deref() != Some(progress) {
            self.needs_user_continuation = false;
            self.push_user(format!("当前目标进度\n{progress}"));
            self.last_progress = Some(progress.to_owned());
        }
    }

    /// 供请求发送前收口：若末尾因折叠无思考链工具批次停在纯 `assistant` 消息，补齐 `user` 衔接避免 DeepSeek 返回 HTTP 400。
    pub(super) fn finish_for_request(&mut self) {
        if self.needs_user_continuation {
            self.push_continuation_user();
        }
    }

    fn push_continuation_user(&mut self) {
        self.needs_user_continuation = false;
        self.push_user(TOOL_SUMMARY_CONTINUATION_PROMPT.to_owned());
    }

    /// 追加 `user` 消息；若尾部已是 `user` 消息则按 `\n\n` 合并（兼容文本与多模态内容数组），防止触发严格端点 HTTP 400。
    fn push_user(&mut self, content: String) {
        if let Some(prev) = self.messages.last_mut().filter(|m| m["role"] == "user") {
            match &mut prev["content"] {
                Value::String(existing) => {
                    if !content.is_empty() {
                        if !existing.is_empty() {
                            existing.push_str("\n\n");
                        }
                        existing.push_str(&content);
                    }
                }
                Value::Array(parts) => {
                    if !content.is_empty() {
                        parts.push(text_part(content));
                    }
                }
                slot => *slot = Value::String(content),
            }
        } else {
            self.messages.push(message("user", Value::String(content)));
        }
    }

    fn push_user_parts(&mut self, mut parts: Vec<Value>) {
        if let Some(prev) = self.messages.last_mut().filter(|m| m["role"] == "user") {
            match &mut prev["content"] {
                Value::String(existing) => {
                    let mut merged = Vec::with_capacity(parts.len() + 1);
                    if !existing.is_empty() {
                        merged.push(text_part(std::mem::take(existing)));
                    }
                    merged.append(&mut parts);
                    prev["content"] = Value::Array(merged);
                }
                Value::Array(existing) => {
                    existing.append(&mut parts);
                }
                slot => *slot = Value::Array(parts),
            }
        } else {
            self.messages.push(message("user", Value::Array(parts)));
        }
    }

    /// 将一条日记记录纳入当前批次。
    pub(super) fn push(
        &mut self,
        event: &DiaryEvent,
        tools: &FrozenTools,
        replay: bool,
        redactor: &Redactor,
        image_ctx: Option<(&dmc_core::storage::FsPaths, &str)>,
    ) -> DmcResult<()> {
        let previous_preset = self.pending_preset.take();
        match event {
            DiaryEvent::TurnPresetApplied {
                turn_id,
                instruction,
                ..
            } => {
                let safe = redactor.redact_for_exit(RedactionExit::LlmRequest, instruction);
                self.pending_preset = Some((turn_id.clone(), safe));
            }
            DiaryEvent::UserInput {
                turn_id,
                text,
                attached_run_id,
                mode,
                images,
                ..
            } => {
                self.flush(false)?;
                self.needs_user_continuation = false;
                let mut content = redactor.redact_for_exit(RedactionExit::LlmRequest, text);
                if let Some((_, instruction)) = previous_preset.filter(|(id, _)| id == turn_id) {
                    content = format!("玩家选择的工作流\n{instruction}\n\n{content}");
                }
                if let Some(run) = attached_run_id {
                    let run = redactor.redact_for_exit_cow(RedactionExit::LlmRequest, run);
                    content.push_str("\n关联运行 ID：");
                    content.push_str(&run);
                }
                if *mode == Some(crate::runtime::HarnessMode::Plan) {
                    content.push_str(
                        "\n[模式：规划只读（Plan），仅允许只读调研与方案输出，禁止修改文件或启动游戏]",
                    );
                }
                self.user_goal = Some(content.clone());
                if images.is_empty() {
                    self.push_user(content);
                } else {
                    // 为正文保留首槽，图片按原顺序直接进入最终数组，避免复制大段 data URL。
                    let mut parts = Vec::with_capacity(images.len() + 1);
                    parts.push(Value::Null);
                    for img in images {
                        let loaded = image_ctx.and_then(|(paths, sid)| {
                            crate::image_store::read_session_image_data_url(
                                paths,
                                sid,
                                &img.attachment_id,
                                &img.mime_type,
                            )
                            .ok()
                        });
                        if let Some(data_url) = loaded {
                            let mut part = json!({"type": "image_url", "image_url": {}});
                            part["image_url"]["url"] = Value::String(data_url);
                            parts.push(part);
                        } else {
                            let safe_name = redactor
                                .redact_for_exit_cow(RedactionExit::LlmRequest, &img.file_name);
                            content.push_str(&format!("\n[附带图片暂不可读：{safe_name}]"));
                        }
                    }
                    if parts.len() == 1 {
                        self.push_user(content);
                    } else {
                        parts[0] = text_part(content);
                        self.push_user_parts(parts);
                    }
                }
            }
            DiaryEvent::AssistantReasoning {
                reasoning_content,
                redacted,
                ..
            } => {
                if self.draft.text.is_some()
                    || self.draft.reasoning.is_some()
                    || self.draft.unsafe_reasoning
                {
                    self.flush(true)?;
                }
                if replay {
                    if *redacted {
                        self.draft.unsafe_reasoning = true;
                    } else {
                        let safe = redactor
                            .redact_for_exit_cow(RedactionExit::LlmRequest, reasoning_content);
                        if matches!(&safe, Cow::Owned(masked) if masked != reasoning_content) {
                            self.draft.unsafe_reasoning = true;
                        } else if !safe.trim().is_empty() {
                            self.draft.reasoning = Some(safe.into_owned());
                        }
                    }
                }
            }
            DiaryEvent::AssistantText { text, .. } => {
                if self.draft.text.is_some() {
                    self.flush(true)?;
                }
                self.draft.text = Some(redactor.redact_for_exit(RedactionExit::LlmRequest, text));
            }
            DiaryEvent::ToolBatchIds { provider_ids } => {
                self.draft.provider_ids = provider_ids.clone();
            }
            DiaryEvent::ToolCall {
                call_index,
                call_id,
                tool_name,
                arguments,
                ..
            } => {
                self.draft.require_reasoning |= replay;
                if tool_name == "goal.update" {
                    self.draft.goal_call_indices.push(*call_index);
                }
                let encoded = tools
                    .cmd_to_tool
                    .get(tool_name)
                    .map(|name| Cow::Borrowed(name.as_str()))
                    .unwrap_or_else(|| Cow::Owned(fallback_tool_name(tool_name)));
                let encoded_args =
                    serialize_redacted_canonical(redactor, RedactionExit::LlmRequest, arguments)?;
                let replay_id = self
                    .draft
                    .provider_ids
                    .get(*call_index)
                    .and_then(Option::as_deref)
                    .filter(|id| {
                        !id.contains('<')
                            && !crate::diary::str_needs_redaction(
                                redactor,
                                RedactionExit::LlmRequest,
                                id,
                            )
                    })
                    .unwrap_or(call_id);
                // A later dictionary may now match even a locally minted ID. Select a
                // fresh, safe wire alias shared by this assistant call and its tool reply.
                let replay_id = if crate::diary::str_needs_redaction(
                    redactor,
                    RedactionExit::LlmRequest,
                    replay_id,
                ) {
                    (0..16)
                        .map(|_| ulid::Ulid::new().to_string())
                        .find(|id| {
                            !crate::diary::str_needs_redaction(
                                redactor,
                                RedactionExit::LlmRequest,
                                id,
                            )
                        })
                        .map(Cow::Owned)
                        .ok_or_else(|| {
                            dmc_core::DmcError::invalid_params("无法安全分配工具回放标识")
                        })?
                } else {
                    Cow::Borrowed(replay_id)
                };
                let mut call = json!({
                    "id": replay_id, "type": "function",
                    "function": { "name": encoded, "arguments": null }
                });
                call["function"]["arguments"] = Value::String(encoded_args);
                self.draft.calls.insert(*call_index, call);
            }
            DiaryEvent::ToolResult {
                call_index,
                call_id,
                content,
                artifact_id,
                status,
                ..
            } => {
                if *status == ToolResultStatus::Ok
                    && self.draft.goal_call_indices.contains(call_index)
                    && content.get("goal").is_some()
                    && content.get("progress").is_some()
                {
                    self.draft.goal_progress = Some(
                        redactor.redact_for_exit(RedactionExit::LlmRequest, &content.to_string()),
                    );
                }
                let encoded_content =
                    tool_content::encode_result(redactor, content, artifact_id.as_deref())?;
                let mut result = json!({"role": "tool", "tool_call_id": self.draft.calls.get(call_index).and_then(|c| c["id"].as_str()).unwrap_or(call_id), "content": null});
                result["content"] = Value::String(encoded_content);
                self.draft.results.insert(*call_index, result);
                if self.draft.results.len() == self.draft.calls.len() {
                    self.flush(true)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
}

fn text_part(text: String) -> Value {
    let mut part = json!({"type": "text"});
    part["text"] = Value::String(text);
    part
}
