//! 对 JSON 字段和值应用同一结构化脱敏出口（`Cow` 借用快路径，干净节点零分配、零重建 `BTreeMap`）。

use std::borrow::Cow;

use super::DiaryEvent;
use dmc_core::security::{RedactionExit, Redactor};
use dmc_core::{DmcError, DmcResult};
use serde_json::{Map, Value};

/// 只读探测 JSON 值中是否存在会被指定出口改写的字符串或键，供调用方跳过不必要克隆。
pub(crate) fn value_needs_redaction(
    redactor: &Redactor,
    exit: RedactionExit,
    value: &Value,
) -> bool {
    match value {
        Value::String(text) => str_needs_redaction(redactor, exit, text),
        Value::Array(items) => items
            .iter()
            .any(|item| value_needs_redaction(redactor, exit, item)),
        Value::Object(fields) => fields.iter().any(|(key, item)| {
            str_needs_redaction(redactor, exit, key) || value_needs_redaction(redactor, exit, item)
        }),
        _ => false,
    }
}

/// 判断单个字符串在指定出口下是否会发生实际改写。
pub(crate) fn str_needs_redaction(redactor: &Redactor, exit: RedactionExit, text: &str) -> bool {
    matches!(
        redactor.redact_for_exit_cow(exit, text),
        Cow::Owned(ref masked) if masked != text
    )
}

/// 原地脱敏 JSON 对象键；仅当存在被改写的键时才重建映射并检查冲突，返回是否发生改写。
pub(crate) fn rekey_object(
    redactor: &Redactor,
    exit: RedactionExit,
    fields: &mut Map<String, Value>,
) -> DmcResult<bool> {
    if !fields
        .keys()
        .any(|key| str_needs_redaction(redactor, exit, key))
    {
        return Ok(false);
    }
    for (key, item) in std::mem::take(fields) {
        let key = match redactor.redact_for_exit_cow(exit, &key) {
            Cow::Borrowed(_) => key,
            Cow::Owned(masked) => masked,
        };
        if fields.insert(key, item).is_some() {
            return Err(DmcError::invalid_params("脱敏后 JSON 字段名冲突"));
        }
    }
    Ok(true)
}

/// 保留 JSON 结构并原地脱敏全部字符串与对象键，返回是否产生任何实际改写。
pub(crate) fn redact_value_tracked(
    redactor: &Redactor,
    exit: RedactionExit,
    value: &mut Value,
) -> DmcResult<bool> {
    match value {
        Value::String(text) => match redactor.redact_for_exit_cow(exit, text) {
            Cow::Borrowed(_) => Ok(false),
            Cow::Owned(masked) => {
                let changed = masked != *text;
                if changed {
                    *text = masked;
                }
                Ok(changed)
            }
        },
        Value::Array(items) => {
            let mut changed = false;
            for item in items {
                changed |= redact_value_tracked(redactor, exit, item)?;
            }
            Ok(changed)
        }
        Value::Object(fields) => {
            let mut changed = false;
            for item in fields.values_mut() {
                changed |= redact_value_tracked(redactor, exit, item)?;
            }
            changed |= rekey_object(redactor, exit, fields)?;
            Ok(changed)
        }
        _ => Ok(false),
    }
}

/// 保留 JSON 结构并脱敏全部字符串和对象键。
pub(crate) fn redact_value(
    redactor: &Redactor,
    exit: RedactionExit,
    value: &mut Value,
) -> DmcResult<()> {
    redact_value_tracked(redactor, exit, value).map(|_| ())
}

/// 在保留日记协议结构的前提下脱敏事件。
pub(crate) fn redact_event(redactor: &Redactor, event: &DiaryEvent) -> DmcResult<Value> {
    if let DiaryEvent::ToolCommitted { result, anchor } = event {
        if !matches!(**result, DiaryEvent::ToolResult { .. }) {
            return Err(DmcError::invalid_params("无效的工具提交凭据"));
        }
        let result = redact_event(redactor, result)?;
        let mut anchor = serde_json::to_value(anchor)?;
        redact_value(redactor, RedactionExit::SessionJsonl, &mut anchor)?;
        return Ok(serde_json::json!({"type":"tool_committed","result":result,"anchor":anchor}));
    }
    let mut tree = serde_json::to_value(event)?;
    // 字段名和枚举标签属于固定协议，递归只清洗载荷及载荷的自定义键。
    if let Some(fields) = tree.as_object_mut() {
        for (key, value) in fields.iter_mut() {
            if matches!(
                key.as_str(),
                "type" | "decision" | "status" | "mode" | "code"
            ) {
                continue;
            }
            if key == "call_id" && value.as_str().is_some_and(is_journal_id) {
                // This namespace is minted locally before dispatch, independent of provider text.
                continue;
            }
            if key == "scope" {
                if let Some(id) = value.get_mut("instance_id") {
                    redact_value(redactor, RedactionExit::SessionJsonl, id)?;
                }
            } else {
                if (key == "content" && matches!(event, DiaryEvent::ToolResult { .. }))
                    || (matches!(key.as_str(), "message" | "hint")
                        && matches!(event, DiaryEvent::TurnError { .. }))
                {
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

pub(crate) fn is_journal_id(id: &str) -> bool {
    id.strip_prefix("dmcj_")
        .is_some_and(|s| ulid::Ulid::from_string(s).is_ok_and(|id| id.to_string() == s))
}
