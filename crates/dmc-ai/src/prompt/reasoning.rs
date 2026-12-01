//! 将模型能力映射为请求参数与历史思考回放策略。两者必须一致，否则 DeepSeek 会拒收工具回合。

use dmc_core::{AiProfileMeta, ReasoningReplayPolicy};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// 对齐 DeepSeek V4 / DSH 的推理深度档位（默认跟随模型原生设置，保证会话级前缀缓存稳定）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningEffort {
    /// 跟随模型原生默认（DeepSeek V4.1 Flash / V4 Pro / Reasoner 默认开启深度思考）。
    #[default]
    Auto,
    /// 显式关闭思考，追求最低延迟。
    Off,
    /// 轻度思考。
    Low,
    /// 深度思考。
    High,
    /// 极致思考（DeepSeek 最高推理预算，其他兼容接口映射为 `high`）。
    Max,
}

/// 解析后实际用于回放历史的策略。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResolvedReasoningPolicy {
    /// 保留工具调用所需的跨轮历史思考链。
    PreserveAcrossTurnsWithTools,
    /// 只保留最近一次玩家输入后的思考链。
    CurrentUserTurnOnly,
    /// 移除全部思考链。
    Omit,
}

/// 结合模型名称、供应商和工具启用状态选择回放策略。
pub fn resolve_reasoning_policy(
    profile: &AiProfileMeta,
    has_tools: bool,
) -> ResolvedReasoningPolicy {
    resolve_reasoning_policy_with_effort(profile, has_tools, ReasoningEffort::Auto)
}

/// 解析指定模型档案在请求体层面实际可生效的推理深度档位。
///
/// 对不支持通过请求参数关闭思考链的推理专用模型（如 `deepseek-reasoner`）或非 DeepSeek 端点，
/// 将无法在请求侧落地的 `Off` 归一为 `Auto`，确保请求参数与历史 `reasoning_content` 回放严格一致（P1-16 / INV-07）。
pub fn effective_reasoning_effort(
    profile: &AiProfileMeta,
    requested: ReasoningEffort,
) -> ReasoningEffort {
    if requested == ReasoningEffort::Off && !can_disable_thinking_in_request(profile) {
        return ReasoningEffort::Auto;
    }
    requested
}

fn can_disable_thinking_in_request(profile: &AiProfileMeta) -> bool {
    if !is_deepseek_official_endpoint(profile) {
        return false;
    }
    let low = profile.model_id.trim().to_ascii_lowercase();
    let bare = low.rsplit('/').next().unwrap_or(&low);
    bare != "deepseek-reasoner" && !bare.contains("deepseek-r1")
}

/// 结合推理深度档位、模型与工具状态选择回放策略，避免非思考模型或关思考时误触发上下文复位。
pub fn resolve_reasoning_policy_with_effort(
    profile: &AiProfileMeta,
    has_tools: bool,
    effort: ReasoningEffort,
) -> ResolvedReasoningPolicy {
    let effort = effective_reasoning_effort(profile, effort);
    if effort == ReasoningEffort::Off {
        return ResolvedReasoningPolicy::Omit;
    }
    match profile.reasoning_replay_policy {
        ReasoningReplayPolicy::PreserveAcrossTurnsWithTools if has_tools => {
            ResolvedReasoningPolicy::PreserveAcrossTurnsWithTools
        }
        ReasoningReplayPolicy::Auto
            if has_tools
                && (is_thinking_profile(profile)
                    || (effort != ReasoningEffort::Auto
                        && is_deepseek_official_endpoint(profile))) =>
        {
            ResolvedReasoningPolicy::PreserveAcrossTurnsWithTools
        }
        ReasoningReplayPolicy::CurrentUserTurnOnly => ResolvedReasoningPolicy::CurrentUserTurnOnly,
        _ => ResolvedReasoningPolicy::Omit,
    }
}

/// 判断给定 `base_url` 是否指向 DeepSeek 官方域名（仅官方端点接受专有 `thinking` 字段与 `max` 档位）。
pub(crate) fn is_deepseek_official_url(base_url: &str) -> bool {
    url::Url::parse(base_url.trim())
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_ascii_lowercase()))
        .is_some_and(|host| host == "deepseek.com" || host.ends_with(".deepseek.com"))
}

/// 判断模型档案是否指向 DeepSeek 官方端点。
pub(crate) fn is_deepseek_official_endpoint(profile: &AiProfileMeta) -> bool {
    is_deepseek_official_url(&profile.base_url)
}

/// 判断模型标识是否需要 OpenAI 新一代 `max_completion_tokens`（`o1`/`o3`/`o4`/`gpt-5` 系列）。
pub(crate) fn uses_max_completion_tokens(model_id: &str) -> bool {
    let low = model_id.trim().to_ascii_lowercase();
    let bare = low.rsplit('/').next().unwrap_or(&low);
    let is_o_series = |prefix: &str| {
        bare == prefix
            || bare
                .strip_prefix(prefix)
                .is_some_and(|rest| rest.starts_with('-') || rest.starts_with('.'))
    };
    is_o_series("o1")
        || is_o_series("o3")
        || is_o_series("o4")
        || bare == "gpt-5"
        || bare.starts_with("gpt-5-")
        || bare.starts_with("gpt-5.")
}

/// 构造 `ai.profile_test` 最小连通性探针载荷，按端点与模型系列自动适配参数名与思考开关。
pub(crate) fn build_profile_test_body(base_url: &str, model_id: &str) -> Value {
    let low = model_id.trim().to_ascii_lowercase();
    let bare = low.rsplit('/').next().unwrap_or(&low);
    let is_ds_non_legacy = is_deepseek_official_url(base_url)
        && bare != "deepseek-reasoner"
        && !bare.contains("deepseek-r1");
    let mut body = json!({
        "model": model_id,
        "messages": [{"role": "user", "content": "ping"}],
        "stream": false,
    });
    if uses_max_completion_tokens(model_id) {
        body["max_completion_tokens"] = json!(16);
    } else {
        body["max_tokens"] = json!(8);
    }
    if is_ds_non_legacy {
        body["thinking"] = json!({"type": "disabled"});
    }
    body
}

/// 判断是否为原生输出思考链的推理模型（先匹配显式思考后缀再排除普通 `deepseek-v3`）。
pub(crate) fn is_thinking_profile(profile: &AiProfileMeta) -> bool {
    let model = profile.model_id.to_ascii_lowercase();
    if [
        "reasoner",
        "thinking",
        "r1",
        "deepseek-flash",
        "deepseek-v4",
    ]
    .iter()
    .any(|hint| model.contains(hint))
    {
        return true;
    }
    if model == "deepseek-chat" || model.starts_with("deepseek-v3") {
        return false;
    }
    false
}
