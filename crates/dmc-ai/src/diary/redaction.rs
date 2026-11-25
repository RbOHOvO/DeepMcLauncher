//! 对 JSON 字段和值应用同一结构化脱敏出口。

use super::DiaryEvent;
use dmc_core::security::{RedactionExit, Redactor};
use dmc_core::{DmcError, DmcResult};
use serde_json::Value;

/// 保留 JSON 结构并脱敏全部字符串和对象键。
pub(crate) fn redact_value(
    redactor: &Redactor,
    exit: RedactionExit,
    value: &mut Value,
) -> DmcResult<()> {
    match value {
        Value::String(text) => *text = redactor.redact_for_exit(exit, text),
        Value::Array(items) => {
            for item in items {
                redact_value(redactor, exit, item)?;
            }
        }
        Value::Object(fields) => {
            for (key, mut item) in std::mem::take(fields) {
                let key = redactor.redact_for_exit(exit, &key);
                redact_value(redactor, exit, &mut item)?;
                if fields.insert(key, item).is_some() {
                    return Err(DmcError::invalid_params("脱敏后 JSON 字段名冲突"));
                }
            }
        }
        _ => {}
    }
    Ok(())
}

/// 在保留日记协议结构的前提下脱敏事件。
pub(crate) fn redact_event(redactor: &Redactor, event: &DiaryEvent) -> DmcResult<Value> {
    let mut tree = serde_json::to_value(event)?;
    // 字段名和枚举标签属于固定协议，递归只清洗载荷及载荷的自定义键。
    if let Some(fields) = tree.as_object_mut() {
        for (key, value) in fields.iter_mut() {
            if matches!(key.as_str(), "type" | "decision" | "status") {
                continue;
            }
            if key == "scope" {
                if let Some(id) = value.get_mut("instance_id") {
                    redact_value(redactor, RedactionExit::SessionJsonl, id)?;
                }
            } else {
                if key == "content" && matches!(event, DiaryEvent::ToolResult { .. }) {
                    redact_value(redactor, RedactionExit::ToolResult, value)?;
                }
                redact_value(redactor, RedactionExit::SessionJsonl, value)?;
            }
        }
    }
    if let DiaryEvent::AssistantReasoning {
        reasoning_content,
        redacted,
        ..
    } = event
    {
        let masked = tree["reasoning_content"].as_str().unwrap_or_default();
        tree["redacted"] = Value::Bool(*redacted || masked != reasoning_content);
    }
    Ok(tree)
}
