//! 请求出口复核。固定协议或思考链命中脱敏规则时阻止发送，避免泄漏或破坏供应商回放校验。

use std::sync::{Arc, Mutex, Weak};

use dmc_core::security::{RedactionExit, Redactor};
use dmc_core::{DmcError, DmcResult};
use serde_json::Value;

use crate::diary::{redact_value, redact_value_tracked, rekey_object, value_needs_redaction};
use crate::prompt::Prompt;

const CHANGED_MSG: &str = "脱敏状态已变化，请重新组装模型请求";

pub(super) fn validate_tool_definitions(prompt: &Prompt, redactor: &Redactor) -> DmcResult<()> {
    if value_needs_redaction(redactor, RedactionExit::LlmRequest, prompt.tools_value()) {
        return Err(DmcError::invalid_params(CHANGED_MSG));
    }
    Ok(())
}

/// 每个客户端仅缓存最近校验过的工具数组与词典修订。不同客户端即使修订号相同也独立校验。
#[derive(Clone, Debug, Default)]
pub(in crate::llm) struct CheckedTools(Arc<Mutex<Option<Validation>>>);

#[derive(Debug)]
struct Validation {
    bytes: Weak<[u8]>,
    revision: u64,
}

impl CheckedTools {
    /// 预构建正文同样只能由共享原始脱敏词典的客户端复用。
    pub(super) fn same_client(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    pub(super) fn check(
        &self,
        prompt: &Prompt,
        redactor: &Redactor,
        revision: u64,
    ) -> DmcResult<()> {
        let bytes = Arc::downgrade(prompt.frozen_tools().encoded_tools());
        {
            let cached = self.0.lock().unwrap_or_else(|error| error.into_inner());
            if cached
                .as_ref()
                .is_some_and(|v| v.revision == revision && v.bytes.ptr_eq(&bytes))
            {
                return Ok(());
            }
        }
        // 扫描字符串和字段名时释放互斥锁，其他会话可以并行校验。
        validate_tool_definitions(prompt, redactor)?;
        *self.0.lock().unwrap_or_else(|error| error.into_inner()) =
            Some(Validation { bytes, revision });
        Ok(())
    }
}

/// Validate both the nested snapshot fields and the final, serialized system messages.
pub(super) fn checked_frozen_messages(
    prompt: &Prompt,
    redactor: &Redactor,
) -> DmcResult<[Value; 2]> {
    let exit = RedactionExit::LlmRequest;
    let mut messages = prompt.frozen_messages(redactor)?;
    if redact_value_tracked(redactor, exit, &mut messages[0])? {
        return Err(DmcError::invalid_params(CHANGED_MSG));
    }
    redact_message_checked(redactor, exit, &mut messages[1], CHANGED_MSG)?;
    Ok(messages)
}

pub(super) fn redact_body_checked(
    redactor: &Redactor,
    body: &mut Value,
    has_tools: bool,
    summary_only: bool,
) -> DmcResult<()> {
    let exit = RedactionExit::LlmRequest;
    let Some(map) = body.as_object_mut() else {
        redact_value(redactor, exit, body)?;
        return Ok(());
    };
    for (key, value) in map.iter_mut() {
        match key.as_str() {
            "tool_choice" => {
                if redact_value_tracked(redactor, exit, value)? && summary_only {
                    return Err(DmcError::invalid_params(CHANGED_MSG));
                }
            }
            "messages" => {
                if let Some(messages) = value.as_array_mut() {
                    for message in messages {
                        redact_message_checked(redactor, exit, message, CHANGED_MSG)?;
                    }
                } else {
                    redact_value(redactor, exit, value)?;
                }
            }
            _ => redact_value(redactor, exit, value)?,
        }
    }
    if rekey_object(redactor, exit, map)?
        && (!map.contains_key("messages")
            || has_tools != map.contains_key("tools")
            || (summary_only && map.get("tool_choice").and_then(Value::as_str) != Some("none")))
    {
        return Err(DmcError::invalid_params(CHANGED_MSG));
    }
    Ok(())
}

fn redact_message_checked(
    redactor: &Redactor,
    exit: RedactionExit,
    message: &mut Value,
    changed_msg: &str,
) -> DmcResult<()> {
    let Some(fields) = message.as_object_mut() else {
        redact_value(redactor, exit, message)?;
        return Ok(());
    };
    let had_reasoning = fields.contains_key("reasoning_content");
    for (key, value) in fields.iter_mut() {
        if key == "reasoning_content" {
            if redact_value_tracked(redactor, exit, value)? {
                return Err(DmcError::invalid_params(changed_msg));
            }
        } else {
            redact_value(redactor, exit, value)?;
        }
    }
    if rekey_object(redactor, exit, fields)?
        && had_reasoning != fields.contains_key("reasoning_content")
    {
        return Err(DmcError::invalid_params(changed_msg));
    }
    Ok(())
}
