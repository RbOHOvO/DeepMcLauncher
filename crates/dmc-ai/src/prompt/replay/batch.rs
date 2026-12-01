//! 在闭合边界提交助手帧。DeepSeek 思考模式要求工具调用携带原思考链，缺失或脱敏时以安全摘要衔接。

use dmc_core::DmcResult;
use serde_json::{json, Value};

use super::{AssistantDraft, ReplayTail};
use crate::prompt::{message, system};

impl ReplayTail {
    /// 关闭当前助手批次并按调用顺序追加工具结果。
    pub(in crate::prompt) fn flush(&mut self, reopen_user_goal: bool) -> DmcResult<()> {
        let mut draft = std::mem::take(&mut self.draft);
        if draft.is_empty() {
            return Ok(());
        }
        let progress = draft.goal_progress.take();
        if draft.unsafe_reasoning {
            self.needs_user_continuation = false;
            self.reset_context(draft, reopen_user_goal)?;
        } else if draft.require_reasoning && !draft.calls.is_empty() && draft.reasoning.is_none() {
            self.reset = true;
            let summary = format!(
                "此前工具批次摘要（该模型步骤没有可回放的思考内容）\n{}",
                safe_summary(draft)?
            );
            // 避免连续出现两条纯 assistant 消息触发严格模型接口 HTTP 400。
            if let Some(prev) = self
                .messages
                .last_mut()
                .filter(|m| m["role"] == "assistant" && m.get("tool_calls").is_none())
            {
                if let Value::String(existing) = &mut prev["content"] {
                    if !existing.is_empty() {
                        existing.push_str("\n\n");
                    }
                    existing.push_str(&summary);
                } else {
                    prev["content"] = Value::String(summary);
                }
            } else {
                self.messages.push(json!({
                    "role": "assistant",
                    "content": summary,
                }));
            }
            self.needs_user_continuation = reopen_user_goal;
        } else {
            if self.needs_user_continuation {
                self.push_continuation_user();
            }
            let content = match draft.text {
                Some(text) => Value::String(text),
                None if draft.calls.is_empty() => Value::String(String::new()),
                None => Value::Null,
            };
            let mut assistant = message("assistant", content);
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
        if reopen_user_goal {
            if let Some(content) = &self.user_goal {
                self.push_user(content.clone());
            }
        }
        Ok(())
    }
}

fn safe_summary(draft: AssistantDraft) -> DmcResult<String> {
    let mut results = Vec::with_capacity(draft.results.len());
    for (index, result) in draft.results {
        let Some(text) = result["content"].as_str() else {
            continue;
        };
        let excerpt: String = text.chars().take(1000).collect();
        let tool = draft
            .calls
            .get(&index)
            .map(|call| &call["function"]["name"]);
        results.push(json!({"tool": tool, "result": excerpt}));
    }
    let mut summary = json!({"last_answer": draft.text});
    summary["tool_results"] = Value::Array(results);
    Ok(serde_json::to_string(&summary)?)
}
