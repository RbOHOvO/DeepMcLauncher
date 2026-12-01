//! 构造脱敏的 Chat Completions 请求，并驱动可取消的 SSE 与脱敏事件推送。

mod error_diag;
mod prepared;
mod stream;
mod stream_deltas;
mod transport;

use prepared::PreparedStep;
/// 请求组装接口与已脱敏的结构化正文。
pub use prepared::{build_chat_request, build_chat_request_with_effort, ChatRequest};
pub(crate) use stream_deltas::publish_usage;
#[cfg(test)]
pub(crate) use stream_deltas::SafeDeltas;

use std::borrow::Cow;
use std::time::Duration;

use dmc_core::security::{RedactionExit, Redactor};
use dmc_core::{AiProfileMeta, DmcError, DmcResult, EventBus, RedactedSecret};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::diary::DiaryEvent;
use crate::llm_sse::StreamResponse;
use crate::prompt::{Prompt, ReasoningEffort};

/// 供应商返回的单步用量与观测指标。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageStats {
    /// 输入 token 数。
    pub prompt_tokens: u64,
    /// 输出 token 数。
    pub completion_tokens: u64,
    /// 总 token 数。
    pub total_tokens: u64,
    /// DeepSeek 报告的命中 token 数。
    pub prompt_cache_hit_tokens: Option<u64>,
    /// DeepSeek 报告的未命中 token 数（DSH 缓存观测指标）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_cache_miss_tokens: Option<u64>,
    /// OpenAI 兼容接口报告的缓存输入 token 数。
    pub cached_tokens: Option<u64>,
}

/// 本次请求所用的会话、轮次和只追加历史。
pub struct ChatTurn<'a> {
    /// 会话 ID，用于实时事件路由。
    pub session_id: &'a str,
    /// 对话轮次 ID，用于实时事件路由。
    pub turn_id: &'a str,
    /// 完整的逻辑日记序列。
    pub diary_events: &'a [DiaryEvent],
    /// 最后追加的目标进度卡文本。
    pub goal_progress: Option<&'a str>,
}

/// 一次模型流完成后的结果及思考链脱敏元数据。
#[derive(Debug)]
pub struct ChatCompletion {
    /// 模型回复与待校验的工具参数。
    pub response: StreamResponse,
    /// 当前回复的思考链发生脱敏，落盘后用于决定安全回放。
    pub reasoning_redacted: bool,
    /// 本次请求因历史思考脱敏而重启上下文。
    pub reasoning_context_reset: bool,
}

/// 支持自定义 Chat Completions 端点的流式客户端。
#[derive(Clone, Debug)]
pub struct LlmClient {
    client: Client,
    checked_tools: prepared::CheckedTools,
    frozen_messages: prepared::PrefixCache,
    redactor: Redactor,
    events: EventBus,
    image_paths: Option<dmc_core::storage::FsPaths>,
}

impl LlmClient {
    /// 创建客户端，使用与核心共享的脱敏词典与事件总线。
    pub fn new(redactor: Redactor, events: EventBus) -> DmcResult<Self> {
        let client = Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(Duration::from_secs(120))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| DmcError::network("无法初始化模型客户端"))?;
        Ok(Self::with_client(client, redactor, events))
    }

    /// 复用核心 `NetClient` 的代理、DoH 与礼貌 `User-Agent`，同时启用 120s 读超时并禁用重定向防携 Key 跳转。
    pub fn from_net_client(
        net: &dmc_core::net::NetClient,
        redactor: Redactor,
        events: EventBus,
    ) -> DmcResult<Self> {
        let client = net.build_http_client_with(
            Some(Duration::from_secs(120)),
            reqwest::redirect::Policy::none(),
        )?;
        Ok(Self::with_client(client, redactor, events))
    }

    fn with_client(client: Client, redactor: Redactor, events: EventBus) -> Self {
        Self {
            client,
            checked_tools: Default::default(),
            frozen_messages: Default::default(),
            redactor,
            events,
            image_paths: None,
        }
    }

    /// 绑定数据根路径以支持多模态图片附件的会话安全回读。
    pub(crate) fn with_paths(mut self, paths: Option<dmc_core::storage::FsPaths>) -> Self {
        self.image_paths = paths;
        self
    }

    /// 发出流式请求并推送脱敏增量。可选凭据只进入受控鉴权头。
    pub async fn stream_chat(
        &self,
        profile: &AiProfileMeta,
        api_key: Option<&RedactedSecret>,
        prompt: &Prompt,
        turn: &ChatTurn<'_>,
        cancel: &CancellationToken,
    ) -> DmcResult<ChatCompletion> {
        self.stream_prepared_step(
            profile,
            api_key,
            prompt,
            turn,
            cancel,
            false,
            ReasoningEffort::Auto,
            None,
        )
        .await
    }

    /// 执行模型步骤，支持总结模式、推理深度与瞬态故障退避重试。
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn stream_prepared_step(
        &self,
        profile: &AiProfileMeta,
        api_key: Option<&RedactedSecret>,
        prompt: &Prompt,
        turn: &ChatTurn<'_>,
        cancel: &CancellationToken,
        summary_only: bool,
        effort: ReasoningEffort,
        prepared: Option<PreparedStep>,
    ) -> DmcResult<ChatCompletion> {
        let request = self.ready_step(
            profile,
            api_key,
            prompt,
            turn,
            summary_only,
            effort,
            prepared,
        )?;
        let http = self.build_http_request(profile, api_key, request.encoded)?;
        let mut response = self
            .stream_once_with_pre_output_retry(&http, request.revision, turn, cancel)
            .await?;
        publish_usage(
            &self.redactor,
            &self.events,
            turn,
            response.usage.clone().unwrap_or_default(),
        );
        let reasoning_redacted = match self
            .redactor
            .redact_for_exit_cow(RedactionExit::ToolResult, &response.reasoning_content)
        {
            Cow::Borrowed(_) => false,
            Cow::Owned(masked) => {
                let changed = masked != response.reasoning_content;
                response.reasoning_content = masked;
                changed
            }
        };
        if let Cow::Owned(masked) = self
            .redactor
            .redact_for_exit_cow(RedactionExit::ToolResult, &response.text)
        {
            response.text = masked;
        }
        Ok(ChatCompletion {
            response,
            reasoning_redacted,
            reasoning_context_reset: request.reasoning_context_reset,
        })
    }

    /// 供 DSH 缓存友好压缩调用的非流式前缀复放请求（复用完整热缓存前缀）。
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn complete_prefix_replay(
        &self,
        profile: &AiProfileMeta,
        api_key: Option<&RedactedSecret>,
        prompt: &Prompt,
        turn: &ChatTurn<'_>,
        effort: ReasoningEffort,
        instruction: &str,
        cancel: &CancellationToken,
    ) -> DmcResult<String> {
        if let Some(key) = api_key {
            self.redactor.register("api_key", key.expose_secret());
        }
        let revision = self.redactor.revision();
        let body = prepared::build_compaction_request(
            profile,
            prompt,
            turn,
            &self.redactor,
            effort,
            instruction,
        )?;
        let http = self.build_http_request(profile, api_key, body)?;
        let response = self.post_json_with_retry(&http, revision, cancel).await?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(120);
        let bytes = match crate::http_read::read_response_bounded(
            response,
            2 * 1024 * 1024,
            deadline,
            cancel,
        )
        .await
        {
            Ok(b) => b,
            Err(crate::http_read::BoundedReadError::Cancelled) => {
                return Err(DmcError::cancelled("已取消压缩摘要"))
            }
            Err(crate::http_read::BoundedReadError::Timeout) => {
                return Err(DmcError::network("读取压缩摘要响应超时"))
            }
            Err(crate::http_read::BoundedReadError::TooLarge) => {
                return Err(DmcError::network("压缩摘要响应超过 2 MiB 安全上限"))
            }
            Err(crate::http_read::BoundedReadError::Transport(_)) => {
                return Err(DmcError::network("读取压缩摘要响应失败"))
            }
        };
        let payload: serde_json::Value = serde_json::from_slice(&bytes)
            .map_err(|_| DmcError::network("压缩摘要响应不是合法 JSON"))?;
        let content = payload
            .pointer("/choices/0/message/content")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();
        Ok(self
            .redactor
            .redact_for_exit(RedactionExit::ToolResult, content))
    }
}
