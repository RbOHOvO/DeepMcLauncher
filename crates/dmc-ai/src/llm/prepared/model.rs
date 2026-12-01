//! 根据模型与端点选择推理档位和压缩预算，保证摘要请求也能复用聊天请求的同一份工具前缀。

use dmc_core::security::{RedactionExit, Redactor};
use dmc_core::{AiProfileMeta, DmcError, DmcResult};
use serde_json::{json, Value};

use super::{assemble_tail, validate_tool_definitions};
use crate::llm::ChatTurn;
use crate::prompt::{
    effective_reasoning_effort, is_deepseek_official_endpoint, is_thinking_profile,
    uses_max_completion_tokens, Prompt, ReasoningEffort,
};

/// 为 DSH 缓存友好压缩构造前缀复放请求：严格继承同模型、同工具表与同推理深度，仅在尾部追加摘要指令。
pub(crate) fn build_compaction_request(
    profile: &AiProfileMeta,
    prompt: &Prompt,
    turn: &ChatTurn<'_>,
    redactor: &Redactor,
    effort: ReasoningEffort,
    instruction: &str,
) -> DmcResult<String> {
    let mut req = assemble_tail(profile, prompt, turn, redactor, true, effort, None)?;
    let safe_instruction = redactor.redact_for_exit(RedactionExit::LlmRequest, instruction);
    if let Some(messages) = req.body["messages"].as_array_mut() {
        if let Some(last) = messages.last_mut().filter(|m| m["role"] == "user") {
            match &mut last["content"] {
                Value::String(existing) => {
                    if !existing.is_empty() {
                        existing.push_str("\n\n");
                    }
                    existing.push_str(&safe_instruction);
                }
                Value::Array(parts) => {
                    parts.push(json!({"type": "text", "text": safe_instruction}));
                }
                slot => *slot = Value::String(safe_instruction),
            }
        } else {
            messages.push(json!({"role": "user", "content": safe_instruction}));
        }
    }
    req.body["stream"] = json!(false);
    let effective = effective_reasoning_effort(profile, effort);
    let reasoning_active = is_thinking_profile(profile)
        || uses_max_completion_tokens(&profile.model_id)
        || (matches!(
            effective,
            ReasoningEffort::Low | ReasoningEffort::High | ReasoningEffort::Max
        ) && (is_deepseek_official_endpoint(profile)
            || supports_standard_reasoning_effort(profile)));
    let token_budget = if reasoning_active { 4096 } else { 1536 };
    if uses_max_completion_tokens(&profile.model_id) {
        req.body["max_completion_tokens"] = json!(token_budget);
    } else {
        req.body["max_tokens"] = json!(token_budget);
    }
    req.body.as_object_mut().map(|m| m.remove("stream_options"));
    validate_tool_definitions(prompt, redactor)?;
    let frozen = super::prefix::encode_frozen_messages(prompt, redactor)?;
    let encoded = req.encode(prompt, &frozen, redactor, true)?;
    let estimated = super::estimate_input_tokens(&encoded);
    let recent = crate::runtime::latest_prompt_tokens(turn.diary_events).unwrap_or(0);
    if profile.context_window > 0
        && estimated.max(recent).saturating_add(token_budget) > profile.context_window as usize
    {
        return Err(DmcError::invalid_params(
            "摘要请求超出模型上下文窗口，使用本地工作记忆。",
        ));
    }
    Ok(encoded)
}

fn supports_standard_reasoning_effort(profile: &AiProfileMeta) -> bool {
    if uses_max_completion_tokens(&profile.model_id) {
        return true;
    }
    let low = profile.model_id.trim().to_ascii_lowercase();
    let bare = low.rsplit('/').next().unwrap_or(&low);
    bare.contains("thinking")
        || bare.contains("reasoning")
        || bare.starts_with("gemini-2.5")
        || bare.starts_with("gemini-3")
}

pub(super) fn apply_effort_fields(
    body: &mut Value,
    profile: &AiProfileMeta,
    effort: ReasoningEffort,
) {
    let effort = effective_reasoning_effort(profile, effort);
    if effort == ReasoningEffort::Auto {
        return;
    }
    let model = profile.model_id.trim().to_ascii_lowercase();
    let bare = model.rsplit('/').next().unwrap_or(&model);
    let is_legacy_reasoner = bare == "deepseek-reasoner" || bare.contains("deepseek-r1");
    if is_deepseek_official_endpoint(profile) {
        match effort {
            ReasoningEffort::Auto => {}
            ReasoningEffort::Off => {
                if !is_legacy_reasoner {
                    body["thinking"] = json!({"type": "disabled"});
                    if model.contains("flash") || model.contains("v4") {
                        body["reasoning_effort"] = json!("none");
                    }
                }
            }
            ReasoningEffort::Low | ReasoningEffort::High | ReasoningEffort::Max => {
                let level = match effort {
                    ReasoningEffort::Low => "low",
                    ReasoningEffort::High => "high",
                    ReasoningEffort::Max => "max",
                    _ => unreachable!(),
                };
                if !is_legacy_reasoner {
                    body["reasoning_effort"] = json!(level);
                    body["thinking"] = json!({"type": "enabled"});
                }
            }
        }
    } else if supports_standard_reasoning_effort(profile) {
        match effort {
            ReasoningEffort::Low => body["reasoning_effort"] = json!("low"),
            ReasoningEffort::High | ReasoningEffort::Max => {
                body["reasoning_effort"] = json!("high");
            }
            ReasoningEffort::Auto | ReasoningEffort::Off => {}
        }
    }
}
