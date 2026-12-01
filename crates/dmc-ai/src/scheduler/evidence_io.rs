//! Measure compact JSON without materializing it and hand owned bodies to the redacting store.

use std::fmt::Write as _;
use std::io::{self, Write};

use dmc_core::storage::ArtifactSummary;
use dmc_core::{AppCore, DmcResult};
use serde_json::Value;

#[derive(Default)]
struct Count(usize);
impl Write for Count {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.0 += data.len();
        Ok(data.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(super) fn json_bytes(value: &impl serde::Serialize) -> DmcResult<usize> {
    let mut count = Count::default();
    serde_json::to_writer(&mut count, value)?;
    Ok(count.0)
}

// The compact formatter emits UTF-8 unchanged except for JSON control bytes, quotes and '\\'.
// Subtract the unescaped length first so an oversized string needs no byte scan.
fn charge_string(text: &str, remaining: usize) -> Option<usize> {
    let remaining = remaining.checked_sub(text.len() + 2)?;
    let escapes = text
        .bytes()
        .map(|b| match b {
            b'"' | b'\\' | 8 | 9 | 10 | 12 | 13 => 1,
            0..=31 => 5,
            _ => 0,
        })
        .sum::<usize>();
    remaining.checked_sub(escapes)
}

fn remaining(value: &Value, budget: usize) -> Option<usize> {
    match value {
        Value::Null | Value::Bool(true) => budget.checked_sub(4),
        Value::Bool(false) => budget.checked_sub(5),
        Value::Number(number) => budget.checked_sub(json_bytes(number).ok()?),
        Value::String(text) => charge_string(text, budget),
        Value::Array(items) => items.iter().try_fold(
            budget.checked_sub(2 + items.len().saturating_sub(1))?,
            |left, item| remaining(item, left),
        ),
        Value::Object(fields) => fields.iter().try_fold(
            budget.checked_sub(2 + fields.len() + fields.len().saturating_sub(1))?,
            |left, (key, item)| remaining(item, charge_string(key, left)?),
        ),
    }
}

pub(super) fn fits(value: &Value, budget: usize) -> bool {
    remaining(value, budget).is_some()
}

/// Keep the pageable [path,value] format while reusing one path buffer across siblings.
fn records(path: &mut String, value: &Value, out: &mut Vec<u8>) -> DmcResult<()> {
    let prefix = path.len();
    match value {
        Value::Object(fields) if fields.values().any(|v| v.is_array() || v.is_object()) => {
            for (key, field) in fields {
                path.push('/');
                path.push_str(key);
                records(path, field, out)?;
                path.truncate(prefix);
            }
        }
        Value::Array(items) if !items.is_empty() => {
            for (index, item) in items.iter().enumerate() {
                write!(path, "/{index}").expect("writing to a String");
                records(path, item, out)?;
                path.truncate(prefix);
            }
        }
        _ => {
            serde_json::to_writer(&mut *out, &(path, value))?;
            out.push(b'\n');
        }
    }
    Ok(())
}

pub(super) enum ArtifactFormat {
    Records,
    ToolOutput,
}

impl ArtifactFormat {
    fn into_body(self, value: Value) -> DmcResult<String> {
        match self {
            Self::Records => {
                let mut bytes = Vec::new();
                records(&mut String::new(), &value, &mut bytes)?;
                Ok(String::from_utf8(bytes).expect("JSON writer produces UTF-8"))
            }
            Self::ToolOutput => match value {
                Value::String(text) => Ok(text),
                other => Ok(serde_json::to_string_pretty(&other)?),
            },
        }
    }
}

pub(super) async fn write(
    core: &AppCore,
    session: &str,
    value: Value,
    format: ArtifactFormat,
) -> DmcResult<ArtifactSummary> {
    let store = core.artifact_store()?;
    let redactor = core.redactor().clone();
    let session = session.to_owned();
    crate::blocking::run(move || {
        // The store redacts the complete text first, including secrets crossing record boundaries.
        let body = format.into_body(value)?;
        store.write_redacted_artifact(&session, &body, &redactor)
    })
    .await
}
