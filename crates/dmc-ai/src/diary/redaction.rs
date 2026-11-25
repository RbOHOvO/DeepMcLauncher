//! 对 JSON 字段和值应用同一结构化脱敏出口。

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
