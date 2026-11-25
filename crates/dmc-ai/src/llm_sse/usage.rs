//! 归一化各流式供应商的输入、输出和缓存用量字段。

use serde::Deserialize;

use crate::llm::UsageStats;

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
            cached_tokens: value
                .prompt_tokens_details
                .and_then(|details| details.cached_tokens),
        }
    }
}
