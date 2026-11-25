//! 从闭合日记批次构造只追加的模型消息。

use std::collections::BTreeMap;

use dmc_core::security::{RedactionExit, Redactor};
use dmc_core::DmcResult;
use serde_json::{json, Value};

use super::system;
use crate::diary::{redact_value, DiaryEvent, ToolResultStatus};
use crate::tools::{canonical_json, FrozenTools};

fn fallback_tool_name(name: &str) -> String {
    let c = crate::tools::encode_tool_name(name);
    let valid = !c.is_empty()
        && c.len() <= 64
        && c.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'));
    if valid {
        c
    } else {
        "unknown_tool".to_owned()
    }
}

#[derive(Default)]
struct AssistantDraft {
    text: Option<String>,
    reasoning: Option<String>,
    unsafe_reasoning: bool,
    require_reasoning: bool,
    goal_call_indices: Vec<usize>,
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
    /// 已闭合并可发送的消息。
    pub(super) messages: Vec<Value>,
    draft: AssistantDraft,
    user_goal: Option<String>,
    /// 是否以脱敏摘要替代不兼容的思考批次。
    pub(super) reset: bool,
    last_progress: Option<String>,
}

impl ReplayTail {
    /// 从冻结前缀开始组装消息。
    pub(super) fn new(messages: Vec<Value>) -> Self {
        Self {
            prefix: messages.len(),
            messages,
            ..Self::default()
        }
    }

    /// 将额外目标说明置于闭合历史之后。
    pub(super) fn append_goal_progress(&mut self, progress: &str) {
        if self.last_progress.as_deref() != Some(progress) {
            self.messages
                .push(json!({"role": "user", "content": format!("当前目标进度\n{progress}")}));
            self.last_progress = Some(progress.to_owned());
        }
    }

    /// 将一条日记记录纳入当前批次。
    pub(super) fn push(
        &mut self,
        event: &DiaryEvent,
        tools: &FrozenTools,
        replay: bool,
        redactor: &Redactor,
    ) -> DmcResult<()> {
        match event {
            DiaryEvent::UserInput {
                text,
                attached_run_id,
                ..
            } => {
                self.flush(false)?;
                let mut content = redactor.redact_for_exit(RedactionExit::LlmRequest, text);
                if let Some(run) = attached_run_id {
                    let run = redactor.redact_for_exit(RedactionExit::LlmRequest, run);
                    content.push_str(&format!("\n关联运行 ID：{run}"));
                }
                self.user_goal = Some(content.clone());
                self.messages
                    .push(json!({"role": "user", "content": content}));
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
                    let safe =
                        redactor.redact_for_exit(RedactionExit::LlmRequest, reasoning_content);
                    if *redacted || safe != *reasoning_content {
                        self.draft.unsafe_reasoning = true;
                    } else if !safe.trim().is_empty() {
                        self.draft.reasoning = Some(safe);
                    }
                }
            }
            DiaryEvent::AssistantText { text, .. } => {
                if self.draft.text.is_some() {
                    self.flush(true)?;
                }
                self.draft.text = Some(redactor.redact_for_exit(RedactionExit::LlmRequest, text));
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
                    .cloned()
                    .unwrap_or_else(|| fallback_tool_name(tool_name));
                let mut arguments = arguments.clone();
                redact_value(redactor, RedactionExit::LlmRequest, &mut arguments)?;
                self.draft.calls.insert(*call_index, json!({
                    "id": call_id, "type": "function",
                    "function": { "name": encoded, "arguments": serde_json::to_string(&canonical_json(arguments))? }
                }));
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
                let mut content = match artifact_id {
                    Some(id) => json!({"summary": content, "artifact_id": id}),
                    None => content.clone(),
                };
                redact_value(redactor, RedactionExit::LlmRequest, &mut content)?;
                self.draft.results.insert(*call_index, json!({
                    "role": "tool", "tool_call_id": call_id, "content": serde_json::to_string(&content)?
                }));
                if self.draft.results.len() == self.draft.calls.len() {
                    self.flush(true)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// 关闭当前助手批次并按调用顺序追加工具结果。
    pub(super) fn flush(&mut self, reopen_user_goal: bool) -> DmcResult<()> {
        let mut draft = std::mem::take(&mut self.draft);
        if draft.is_empty() {
            return Ok(());
        }
        let progress = draft.goal_progress.take();
        if draft.unsafe_reasoning {
            self.reset_context(draft, reopen_user_goal)?;
        } else if draft.require_reasoning && !draft.calls.is_empty() && draft.reasoning.is_none() {
            self.reset = true;
            self.messages.push(json!({
                "role": "assistant",
                "content": format!(
                    "此前工具批次摘要（该模型步骤没有可回放的思考内容）\n{}",
                    safe_summary(draft)?
                ),
            }));
        } else {
            let mut assistant = json!({"role": "assistant", "content": draft.text});
            if let Some(reasoning) = draft.reasoning {
                assistant["reasoning_content"] = Value::String(reasoning);
            }
            if !draft.calls.is_empty() {
                assistant["tool_calls"] = Value::Array(draft.calls.into_values().collect());
            }
            self.messages.push(assistant);
            self.messages.extend(draft.results.into_values());
        }
        if let Some(progress) = progress {
            self.append_goal_progress(&progress);
        }
        Ok(())
    }

    fn reset_context(&mut self, draft: AssistantDraft, reopen_user_goal: bool) -> DmcResult<()> {
        self.reset = true;
        self.messages.truncate(self.prefix);
        self.last_progress = None;
        let details = safe_summary(draft)?;
        self.messages.push(system(format!(
            "思考内容已脱敏。以下是新上下文的安全摘要，请通过只读工具核对现状。\n{details}"
        )));
        if let Some(content) = self.user_goal.as_ref().filter(|_| reopen_user_goal) {
            self.messages
                .push(json!({"role": "user", "content": content}));
        }
        Ok(())
    }
}

fn safe_summary(draft: AssistantDraft) -> DmcResult<String> {
    let results: Vec<_> = draft.results.into_iter().filter_map(|(index, result)| {
        let content: String = result["content"].as_str()?.chars().take(1000).collect();
        Some(json!({"tool": draft.calls.get(&index).map(|call| &call["function"]["name"]), "result": content}))
    }).collect();
    Ok(serde_json::to_string(
        &json!({"last_answer": draft.text, "tool_results": results}),
    )?)
}
