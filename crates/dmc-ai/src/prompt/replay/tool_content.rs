//! 将日记中的工具参数及结果编码成模型要求的 JSON 字符串，只有脱敏或键序调整时才复制数据。

use dmc_core::security::{RedactionExit, Redactor};
use dmc_core::DmcResult;
use serde::Serialize;
use serde_json::{json, Value};

use crate::diary::{redact_value, str_needs_redaction, value_needs_redaction};
use crate::tools::{canonical_json, is_canonical_json};

#[derive(Serialize)]
struct ArtifactToolContent<'a> {
    artifact_id: &'a str,
    summary: &'a Value,
}

pub(super) fn serialize_redacted_canonical(
    redactor: &Redactor,
    exit: RedactionExit,
    value: &Value,
) -> DmcResult<String> {
    if !value_needs_redaction(redactor, exit, value) && is_canonical_json(value) {
        return Ok(serde_json::to_string(value)?);
    }
    let mut owned = value.clone();
    redact_value(redactor, exit, &mut owned)?;
    Ok(serde_json::to_string(&canonical_json(owned))?)
}

pub(super) fn fallback_tool_name(name: &str) -> String {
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

/// 外置产物必须连同摘要回放，借用结构体的字段顺序与规范 JSON 对象一致。
pub(super) fn encode_result(
    redactor: &Redactor,
    content: &Value,
    artifact_id: Option<&str>,
) -> DmcResult<String> {
    match artifact_id {
        Some(id)
            if !value_needs_redaction(redactor, RedactionExit::LlmRequest, content)
                && is_canonical_json(content)
                && !str_needs_redaction(redactor, RedactionExit::LlmRequest, id)
                && !str_needs_redaction(redactor, RedactionExit::LlmRequest, "artifact_id")
                && !str_needs_redaction(redactor, RedactionExit::LlmRequest, "summary") =>
        {
            Ok(serde_json::to_string(&ArtifactToolContent {
                artifact_id: id,
                summary: content,
            })?)
        }
        Some(id) => {
            let mut wrapped = json!({"summary": content, "artifact_id": id});
            redact_value(redactor, RedactionExit::LlmRequest, &mut wrapped)?;
            Ok(serde_json::to_string(&canonical_json(wrapped))?)
        }
        None => serialize_redacted_canonical(redactor, RedactionExit::LlmRequest, content),
    }
}
