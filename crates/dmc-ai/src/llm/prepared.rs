//! 在发送前冻结已脱敏的请求字节，并按脱敏修订与总结模式复核。

use dmc_core::security::{RedactionExit, Redactor};
use dmc_core::{AiProfileMeta, DmcError, DmcResult, RedactedSecret};
use serde_json::{json, Value};

use super::{ChatTurn, LlmClient};
use crate::diary::redact_value;
use crate::prompt::{resolve_reasoning_policy, Prompt};

/// 序列化前完成脱敏的模型请求及本地元数据。
pub struct ChatRequest {
    /// Chat Completions 请求载荷。
    pub body: Value,
    /// 请求使用了安全摘要重启上下文。
    pub reasoning_context_reset: bool,
}

/// 组装并清洗完整请求，保持原始 JSON 字符串边界内的秘密可匹配。
pub fn build_chat_request(
    profile: &AiProfileMeta,
    prompt: &Prompt,
    turn: &ChatTurn<'_>,
    redactor: &Redactor,
) -> DmcResult<ChatRequest> {
    assemble(profile, prompt, turn, redactor, false)
}

fn assemble(
    profile: &AiProfileMeta,
    prompt: &Prompt,
    turn: &ChatTurn<'_>,
    redactor: &Redactor,
    summary_only: bool,
) -> DmcResult<ChatRequest> {
    let tools: Value = serde_json::from_slice(prompt.tools_json())?;
    let has_tools = tools.as_array().is_some_and(|tools| !tools.is_empty());
    let policy = resolve_reasoning_policy(profile, has_tools);
    let replay = prompt.messages(turn.diary_events, policy, turn.goal_progress, redactor)?;
    let mut body = json!({
        "model": profile.model_id, "messages": replay.messages, "stream": true,
        "stream_options": {"include_usage": true}
    });
    if has_tools {
        body["tools"] = tools;
    }
    if summary_only {
        body["tool_choice"] = json!("none");
    }
    let signature_fields = |body: &Value| -> Vec<Value> {
        body["messages"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|message| message["reasoning_content"].clone())
            .collect()
    };
    let reasoning = signature_fields(&body);
    let original_tools = body["tools"].clone();
    let static_message = body["messages"][0].clone();
    redact_value(redactor, RedactionExit::LlmRequest, &mut body)?;
    if signature_fields(&body) != reasoning
        || (summary_only && body["tool_choice"] != "none")
        || body["tools"] != original_tools
        || body["messages"][0] != static_message
    {
        return Err(DmcError::invalid_params(
            "脱敏状态已变化，请重新组装模型请求",
        ));
    }
    Ok(ChatRequest {
        body,
        reasoning_context_reset: replay.reasoning_context_reset,
    })
}

/// 已完成嵌套脱敏和 JSON 编码的单步请求。
pub(crate) struct PreparedStep {
    /// 可直接作为 HTTP 正文发出的 UTF-8 JSON。
    pub(super) encoded: String,
    /// 历史思考链是否曾触发安全上下文重建。
    pub(super) reasoning_context_reset: bool,
    revision: u64,
    summary_only: bool,
}

impl PreparedStep {
    /// 按既有规则估算最终 JSON 中的 ASCII 与非 ASCII token。
    pub(crate) fn input_tokens(&self) -> usize {
        let ascii = self.encoded.bytes().filter(u8::is_ascii).count();
        let others = self.encoded.chars().filter(|ch| !ch.is_ascii()).count();
        ascii.div_ceil(4) + others
    }
}

impl LlmClient {
    /// 在回放前登记正在使用的凭据，将完整请求一次编码为传输正文。
    pub(crate) fn prepare_step(
        &self,
        profile: &AiProfileMeta,
        api_key: Option<&RedactedSecret>,
        prompt: &Prompt,
        turn: &ChatTurn<'_>,
        summary_only: bool,
    ) -> DmcResult<PreparedStep> {
        if let Some(key) = api_key {
            self.redactor.register("api_key", key.expose_secret());
        }
        // 在开始组装前取版本，使构造期间生效的脱敏规则也会触发发送前重建。
        let revision = self.redactor.revision();
        let request = assemble(profile, prompt, turn, &self.redactor, summary_only)?;
        Ok(PreparedStep {
            encoded: serde_json::to_string(&request.body)?,
            reasoning_context_reset: request.reasoning_context_reset,
            revision,
            summary_only,
        })
    }

    /// 复核预构建正文，检查点、总结模式或词典变化时重新编码。
    pub(super) fn ready_step(
        &self,
        profile: &AiProfileMeta,
        api_key: Option<&RedactedSecret>,
        prompt: &Prompt,
        turn: &ChatTurn<'_>,
        summary_only: bool,
        mut prepared: Option<PreparedStep>,
    ) -> DmcResult<PreparedStep> {
        loop {
            if let Some(step) = prepared {
                if step.summary_only == summary_only && step.revision == self.redactor.revision() {
                    return Ok(step);
                }
            }
            prepared = Some(self.prepare_step(profile, api_key, prompt, turn, summary_only)?);
        }
    }
}

#[cfg(test)]
mod tests;
