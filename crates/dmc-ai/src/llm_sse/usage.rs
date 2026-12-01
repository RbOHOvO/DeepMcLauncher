//! 归一化各流式供应商的输入、输出、缓存用量与 SSE JSON 载荷帧结构。

use std::collections::{BTreeMap, BTreeSet};

use dmc_core::{DmcError, DmcResult};
use serde::de::{SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::Value;

use super::StreamToolCall;
use crate::llm::UsageStats;

/// 通常每帧只有一个 index=0 候选。仅在同一帧含多个此类候选时才分配数组。
#[derive(Default)]
pub(super) struct Choices {
    first: Option<Choice>,
    rest: Vec<Choice>,
}

impl Choices {
    pub(super) fn into_iter(self) -> impl Iterator<Item = Choice> {
        self.first.into_iter().chain(self.rest)
    }
}

impl<'de> Deserialize<'de> for Choices {
    fn deserialize<D: Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        struct ChoicesVisitor;

        impl<'de> Visitor<'de> for ChoicesVisitor {
            type Value = Choices;

            fn expecting(&self, fmt: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                fmt.write_str("an array of stream choices or null")
            }

            fn visit_unit<E>(self) -> Result<Choices, E> {
                Ok(Choices::default())
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Choices, A::Error> {
                let mut choices = Choices::default();
                while let Some(choice) = seq.next_element::<Choice>()? {
                    if choice.index == 0 {
                        if choices.first.is_none() {
                            choices.first = Some(choice);
                        } else {
                            choices.rest.push(choice);
                        }
                    }
                }
                Ok(choices)
            }
        }
        de.deserialize_any(ChoicesVisitor)
    }
}

#[derive(Deserialize)]
pub(super) struct Frame {
    #[serde(default)]
    pub(super) choices: Choices,
    pub(super) usage: Option<ProviderUsage>,
    pub(super) error: Option<Value>,
}

#[derive(Deserialize)]
pub(super) struct Choice {
    #[serde(default)]
    pub(super) index: usize,
    pub(super) delta: Option<Delta>,
    pub(super) finish_reason: Option<String>,
}

#[derive(Default, Deserialize)]
pub(super) struct Delta {
    pub(super) content: Option<String>,
    #[serde(alias = "reasoning")]
    pub(super) reasoning_content: Option<String>,
    pub(super) tool_calls: Option<Vec<CallDelta>>,
}

#[derive(Deserialize)]
pub(super) struct CallDelta {
    #[serde(default)]
    pub(super) index: usize,
    pub(super) id: Option<String>,
    pub(super) function: Option<FunctionDelta>,
}

#[derive(Deserialize)]
pub(super) struct FunctionDelta {
    pub(super) name: Option<String>,
    pub(super) arguments: Option<String>,
}

/// OpenAI 兼容流使用的可选用量结构。
#[derive(Deserialize)]
pub(super) struct ProviderUsage {
    #[serde(default)]
    prompt_tokens: u64,
    #[serde(default)]
    completion_tokens: u64,
    #[serde(default)]
    total_tokens: u64,
    prompt_cache_hit_tokens: Option<u64>,
    prompt_cache_miss_tokens: Option<u64>,
    prompt_tokens_details: Option<PromptTokenDetails>,
}

#[derive(Deserialize)]
struct PromptTokenDetails {
    cached_tokens: Option<u64>,
}

impl From<ProviderUsage> for UsageStats {
    fn from(value: ProviderUsage) -> Self {
        Self {
            prompt_tokens: value.prompt_tokens,
            completion_tokens: value.completion_tokens,
            total_tokens: value.total_tokens,
            prompt_cache_hit_tokens: value.prompt_cache_hit_tokens,
            prompt_cache_miss_tokens: value.prompt_cache_miss_tokens,
            cached_tokens: value
                .prompt_tokens_details
                .and_then(|details| details.cached_tokens),
        }
    }
}

/// 提取流式错误载荷中的可读诊断摘要，保留真实报错原因。
pub(super) fn format_stream_error(err: &Value) -> String {
    let detail = err
        .pointer("/message")
        .and_then(Value::as_str)
        .or_else(|| err.as_str())
        .map(str::to_owned)
        .unwrap_or_else(|| err.to_string());
    let clean: String = detail
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(220)
        .collect();
    if clean.is_empty() {
        "模型供应商返回流式错误".to_owned()
    } else {
        format!("模型供应商返回流式错误：{clean}")
    }
}

/// 当上游返回 HTTP 200 但正文并非 SSE（无任何 `data:` 行）且含 JSON 错误对象时提取真实错误信息。
pub(super) fn extract_non_sse_json_error(raw: &[u8]) -> Option<String> {
    let trimmed = raw
        .strip_prefix(&[0xEF, 0xBB, 0xBF])
        .unwrap_or(raw)
        .trim_ascii();
    if trimmed.is_empty() {
        return None;
    }
    let val: Value = serde_json::from_slice(trimmed).ok()?;
    if let Some(err) = val.get("error").filter(|v| !v.is_null()) {
        return Some(format_stream_error(err));
    }
    let msg = val
        .get("message")
        .or_else(|| val.get("detail"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let clean: String = msg
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(220)
        .collect();
    (!clean.is_empty()).then(|| format!("模型供应商返回流式错误：{clean}"))
}

#[derive(Default)]
pub(super) struct CallParts {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) arguments: String,
}

pub(super) fn append_piece(slot: &mut String, piece: Option<String>) {
    if let Some(piece) = piece {
        if slot.is_empty() {
            *slot = piece;
        } else {
            slot.push_str(&piece);
        }
    }
}

/// 追加工具 `id` 或 `name` 分片；部分代理每帧重复完整值时不重复拼接。
pub(super) fn append_dedup_piece(slot: &mut String, piece: Option<String>) {
    if let Some(piece) = piece {
        if piece.is_empty() || (!slot.is_empty() && piece == *slot) {
            return;
        }
        if slot.is_empty() {
            *slot = piece;
        } else {
            slot.push_str(&piece);
        }
    }
}

/// 将稀疏或非零起始的供应商块下标稠密归一化为 `0..n`，校验 ID 唯一性及参数 JSON 对象。
pub(super) fn finalize_tool_calls(
    calls: BTreeMap<usize, CallParts>,
) -> DmcResult<Vec<StreamToolCall>> {
    let mut ids = BTreeSet::new();
    let mut out = Vec::with_capacity(calls.len());
    for (index, call) in calls.into_values().enumerate() {
        if call.id.is_empty()
            || !ids.insert(call.id.clone())
            || call.name.is_empty()
            || !call
                .name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
        {
            return Err(DmcError::network("模型返回重复或不完整的工具调用"));
        }
        let arguments: Value = if call.arguments.trim().is_empty() {
            serde_json::json!({})
        } else {
            serde_json::from_str(&call.arguments)
                .map_err(|_| DmcError::network("模型工具参数不是完整的 JSON"))?
        };
        if !arguments.is_object() {
            return Err(DmcError::network("模型工具参数必须为 JSON 对象"));
        }
        out.push(StreamToolCall {
            index,
            id: call.id,
            name: call.name,
            arguments,
        });
    }
    Ok(out)
}
