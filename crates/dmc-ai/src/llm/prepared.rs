//! 在发送前冻结已脱敏的请求字节，并按脱敏修订与总结模式复核。

mod model;
mod prefix;
mod redaction;

pub(crate) use model::build_compaction_request;
pub(super) use prefix::PrefixCache;
pub(super) use redaction::CheckedTools;

use dmc_core::security::Redactor;
use dmc_core::{AiProfileMeta, DmcError, DmcResult, RedactedSecret};
use serde_json::{json, Value};

use super::{ChatTurn, LlmClient};
use crate::prompt::{resolve_reasoning_policy_with_effort, Prompt, ReasoningEffort};
use model::apply_effort_fields;
use redaction::{redact_body_checked, validate_tool_definitions};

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
    build_chat_request_with_effort(profile, prompt, turn, redactor, ReasoningEffort::Auto)
}

/// 按指定推理深度档位组装脱敏请求（DeepSeek V4 / 兼容端点对齐 DSH 参数）。
pub fn build_chat_request_with_effort(
    profile: &AiProfileMeta,
    prompt: &Prompt,
    turn: &ChatTurn<'_>,
    redactor: &Redactor,
    effort: ReasoningEffort,
) -> DmcResult<ChatRequest> {
    let mut request = assemble_tail(profile, prompt, turn, redactor, false, effort, None)?;
    request.check_tail(redactor, false)?;
    let frozen = redaction::checked_frozen_messages(prompt, redactor)?;
    request.body["messages"]
        .as_array_mut()
        .expect("assembled messages")
        .splice(..0, frozen);
    validate_tool_definitions(prompt, redactor)?;
    // 对外结构化 API 返回自有 Value，只有这个明确需要所有权的入口复制工具树。
    if request.body.get("tools").is_some() {
        request.body["tools"] = prompt.tools_value().clone();
    }
    Ok(request)
}

fn assemble_tail(
    profile: &AiProfileMeta,
    prompt: &Prompt,
    turn: &ChatTurn<'_>,
    redactor: &Redactor,
    summary_only: bool,
    effort: ReasoningEffort,
    image_paths: Option<&dmc_core::storage::FsPaths>,
) -> DmcResult<ChatRequest> {
    let tools = prompt.tools_value();
    let has_tools = tools.as_array().is_some_and(|items| !items.is_empty());
    let policy = resolve_reasoning_policy_with_effort(profile, has_tools, effort);
    let image_ctx = image_paths.map(|p| (p, turn.session_id));
    let replay = prompt.message_tail(
        turn.diary_events,
        policy,
        turn.goal_progress,
        redactor,
        image_ctx,
    )?;
    let mut body = json!({
        "model": profile.model_id, "messages": null, "stream": true,
        "stream_options": {"include_usage": true}
    });
    body["messages"] = Value::Array(replay.messages);
    if has_tools {
        // 占位键参加协议键脱敏与排序；编码时从冻结表借入其完整 JSON 数组。
        body["tools"] = Value::Null;
    }
    if summary_only {
        body["tool_choice"] = json!("none");
    }
    apply_effort_fields(&mut body, profile, effort);
    Ok(ChatRequest {
        body,
        reasoning_context_reset: replay.reasoning_context_reset,
    })
}

impl ChatRequest {
    fn check_tail(&mut self, redactor: &Redactor, summary_only: bool) -> DmcResult<()> {
        let has_tools = self.body.get("tools").is_some();
        redact_body_checked(redactor, &mut self.body, has_tools, summary_only)
    }

    /// 顺序沿用 serde_json 对象迭代器，普通字段由 serde 编码；冻结数组只复制一次规范字节。
    fn encode(
        &mut self,
        prompt: &Prompt,
        frozen_messages: &prefix::EncodedPrefix,
        redactor: &Redactor,
        summary_only: bool,
    ) -> DmcResult<String> {
        self.check_tail(redactor, summary_only)?;
        let frozen_messages = frozen_messages.as_bytes();
        let fields = self
            .body
            .as_object()
            .ok_or_else(|| DmcError::internal("模型请求须为 JSON 对象"))?;
        let mut bytes =
            Vec::with_capacity(prompt.tools_json().len() + frozen_messages.len() + 4096);
        bytes.push(b'{');
        for (index, (key, value)) in fields.iter().enumerate() {
            if index > 0 {
                bytes.push(b',');
            }
            serde_json::to_writer(&mut bytes, key)?;
            bytes.push(b':');
            if key == "tools" {
                bytes.extend_from_slice(prompt.tools_json());
            } else if key == "messages" {
                bytes.push(b'[');
                bytes.extend_from_slice(frozen_messages);
                for message in value.as_array().expect("assembled messages") {
                    bytes.push(b',');
                    serde_json::to_writer(&mut bytes, message)?;
                }
                bytes.push(b']');
            } else {
                serde_json::to_writer(&mut bytes, value)?;
            }
        }
        bytes.push(b'}');
        String::from_utf8(bytes).map_err(|_| DmcError::internal("模型请求 JSON 不是 UTF-8"))
    }
}

/// 已完成嵌套脱敏和 JSON 编码的单步请求。
pub(crate) struct PreparedStep {
    /// 可直接作为 HTTP 正文发出的 UTF-8 JSON。
    pub(super) encoded: String,
    /// 历史思考链是否曾触发安全上下文重建。
    pub(super) reasoning_context_reset: bool,
    pub(super) revision: u64,
    checked_by: CheckedTools,
    summary_only: bool,
    effort: ReasoningEffort,
}

impl PreparedStep {
    #[cfg(test)]
    pub(crate) fn encoded(&self) -> &str {
        &self.encoded
    }

    /// 按既有规则单趟字节扫描估算最终 JSON 中的 ASCII 与非 ASCII token；
    /// 自动跳过内联 `data:image/...;base64,...` 载荷并按每张图片 ~1024 token 折算，防止图片触发误压缩。
    pub(crate) fn input_tokens(&self) -> usize {
        estimate_input_tokens(&self.encoded)
    }
}

fn estimate_input_tokens(encoded: &str) -> usize {
    const DATA_IMG_PREFIX: &str = r#""image_url":{"url":"data:image/"#;
    let mut ascii = 0usize;
    let mut others = 0usize;
    let mut image_tokens = 0usize;
    let mut rest = encoded;
    while let Some(pos) = rest.find(DATA_IMG_PREFIX) {
        for &byte in &rest.as_bytes()[..pos] {
            if byte < 0x80 {
                ascii += 1;
            } else if byte >= 0xC0 {
                others += 1;
            }
        }
        let after_quote = &rest[pos + DATA_IMG_PREFIX.len()..];
        if let Some(end_quote) = after_quote.find('"') {
            image_tokens += 1024;
            rest = &after_quote[end_quote + 1..];
        } else {
            rest = after_quote;
            break;
        }
    }
    for &byte in rest.as_bytes() {
        if byte < 0x80 {
            ascii += 1;
        } else if byte >= 0xC0 {
            others += 1;
        }
    }
    ascii.div_ceil(4) + others + image_tokens
}

impl LlmClient {
    /// 在回放前登记正在使用的凭据，将完整请求一次编码为传输正文。
    #[cfg(test)]
    pub(crate) fn prepare_step(
        &self,
        profile: &AiProfileMeta,
        api_key: Option<&RedactedSecret>,
        prompt: &Prompt,
        turn: &ChatTurn<'_>,
        summary_only: bool,
    ) -> DmcResult<PreparedStep> {
        self.prepare_step_with_effort(
            profile,
            api_key,
            prompt,
            turn,
            summary_only,
            ReasoningEffort::Auto,
        )
    }

    /// 按指定推理深度预构建请求正文。
    pub(crate) fn prepare_step_with_effort(
        &self,
        profile: &AiProfileMeta,
        api_key: Option<&RedactedSecret>,
        prompt: &Prompt,
        turn: &ChatTurn<'_>,
        summary_only: bool,
        effort: ReasoningEffort,
    ) -> DmcResult<PreparedStep> {
        if let Some(key) = api_key {
            self.redactor.register("api_key", key.expose_secret());
        }
        // 在开始组装前取版本，使构造期间生效的脱敏规则也会触发发送前重建。
        let revision = self.redactor.revision();
        self.checked_tools.check(prompt, &self.redactor, revision)?;
        let frozen = self.frozen_messages.get(prompt, &self.redactor, revision)?;
        let mut request = assemble_tail(
            profile,
            prompt,
            turn,
            &self.redactor,
            summary_only,
            effort,
            self.image_paths.as_ref(),
        )?;
        Ok(PreparedStep {
            encoded: request.encode(prompt, &frozen, &self.redactor, summary_only)?,
            reasoning_context_reset: request.reasoning_context_reset,
            revision,
            checked_by: self.checked_tools.clone(),
            summary_only,
            effort,
        })
    }

    /// 复核预构建正文，检查点、总结模式、推理深度或词典变化时重新编码。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn ready_step(
        &self,
        profile: &AiProfileMeta,
        api_key: Option<&RedactedSecret>,
        prompt: &Prompt,
        turn: &ChatTurn<'_>,
        summary_only: bool,
        effort: ReasoningEffort,
        mut prepared: Option<PreparedStep>,
    ) -> DmcResult<PreparedStep> {
        loop {
            if let Some(step) = prepared {
                if step.summary_only == summary_only
                    && step.effort == effort
                    && step.checked_by.same_client(&self.checked_tools)
                    && step.revision == self.redactor.revision()
                {
                    let window = profile.context_window as usize;
                    if window != 0 {
                        let input = step.input_tokens();
                        let output = (window / 8).clamp(1, 4096);
                        if input.saturating_add(output) > window {
                            return Err(DmcError::invalid_params(format!(
                                "当前请求约需 {input} 个输入 token，加上预留回复的 {output} 个 token 超出 {window} 上下文窗口。请缩短消息、减少附件或选择更大上下文的模型。"
                            )));
                        }
                    }
                    return Ok(step);
                }
            }
            prepared = Some(self.prepare_step_with_effort(
                profile,
                api_key,
                prompt,
                turn,
                summary_only,
                effort,
            )?);
        }
    }
}

#[cfg(test)]
mod cache_tests;
#[cfg(test)]
mod tests;
