//! 构造脱敏的 Chat Completions 请求，并驱动可取消的 SSE 与脱敏事件推送。

use std::io::{self, Cursor, Read, Write};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

use crate::profile_credentials::completion_url;
use dmc_core::security::{RedactionExit, Redactor};
use dmc_core::{
    AiProfileMeta, DmcError, DmcResult, EventBus, RedactedSecret, TOPIC_AI_STREAM_DELTA,
};
use futures_util::StreamExt;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::diary::{redact_value, DiaryEvent};
use crate::llm_sse::{SseParser, StreamDelta, StreamResponse};
use crate::prompt::{resolve_reasoning_policy, Prompt};
use crate::{AiStreamDelta, AiStreamDeltaEvent};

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

/// 序列化前完成脱敏的模型请求及本地元数据。
pub struct ChatRequest {
    /// Chat Completions 请求载荷。
    pub body: Value,
    /// 请求使用了安全摘要重启上下文。
    pub reasoning_context_reset: bool,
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

/// 组装并清洗完整请求，保持原始 JSON 字符串边界内的秘密可匹配。
pub fn build_chat_request(
    profile: &AiProfileMeta,
    prompt: &Prompt,
    turn: &ChatTurn<'_>,
    redactor: &Redactor,
) -> DmcResult<ChatRequest> {
    let tools: Value = serde_json::from_slice(prompt.tools_json())?;
    let has_tools = tools.as_array().is_some_and(|tools| !tools.is_empty());
    let policy = resolve_reasoning_policy(profile, has_tools);
    let replay = prompt.messages(turn.diary_events, policy, turn.goal_progress, redactor)?;
    let mut body = json!({
        "model": profile.model_id, "messages": replay.messages, "stream": true,
        "stream_options": {"include_usage": true}
    });
    if has_tools {
        body["tools"] = tools;
    }
    let signature_fields = |body: &Value| -> Vec<Value> {
        body["messages"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|message| message["reasoning_content"].clone())
            .collect()
    };
    let reasoning = signature_fields(&body);
    let original_tools = body["tools"].clone();
    let static_message = body["messages"][0].clone();
    redact_value(redactor, RedactionExit::LlmRequest, &mut body)?;
    if signature_fields(&body) != reasoning
        || body["tools"] != original_tools
        || body["messages"][0] != static_message
    {
        return Err(DmcError::invalid_params(
            "脱敏状态已变化，请重新组装模型请求",
        ));
    }
    Ok(ChatRequest {
        body,
        reasoning_context_reset: replay.reasoning_context_reset,
    })
}

/// 支持自定义 Chat Completions 端点的流式客户端。
#[derive(Clone, Debug)]
pub struct LlmClient {
    client: Client,
    redactor: Redactor,
    events: EventBus,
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
        Ok(Self {
            client,
            redactor,
            events,
        })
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
        Ok(Self {
            client,
            redactor,
            events,
        })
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
        self.stream_step(profile, api_key, prompt, turn, cancel, false)
            .await
    }

    /// 执行模型步骤，支持只生成总结的请求。
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn stream_step(
        &self,
        profile: &AiProfileMeta,
        api_key: Option<&RedactedSecret>,
        prompt: &Prompt,
        turn: &ChatTurn<'_>,
        cancel: &CancellationToken,
        summary_only: bool,
    ) -> DmcResult<ChatCompletion> {
        let api_key = api_key
            .map(RedactedSecret::expose_secret)
            .filter(|key| !key.is_empty());
        if let Some(key) = api_key {
            self.redactor.register("api_key", key);
        }
        let mut request = build_chat_request(profile, prompt, turn, &self.redactor)?;
        if summary_only {
            request.body["tool_choice"] = json!("none");
        }
        let mut builder = self
            .client
            .post(completion_url(&profile.base_url)?)
            .json(&request.body);
        if let Some(key) = api_key {
            builder = builder.bearer_auth(key);
        }
        let response = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(DmcError::cancelled("已取消模型生成")),
            response = builder.send() => response.map_err(|_| DmcError::network("无法连接模型服务"))?,
        };
        if !response.status().is_success() {
            return Err(DmcError::network(format!(
                "模型接口返回 HTTP {}",
                response.status().as_u16()
            )));
        }
        let mut publisher = SafeDeltas::new(&self.redactor, &self.events, turn);
        let mut stream = response.bytes_stream();
        let mut parser = SseParser::new(cancel.clone());
        while !parser.is_done() {
            let next = tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(DmcError::cancelled("已取消模型生成")),
                next = stream.next() => next,
            };
            let Some(bytes) = next else { break };
            let bytes = bytes.map_err(|_| DmcError::network("模型流式连接中断"))?;
            publisher.push(parser.feed(&bytes)?);
        }
        let (mut response, tail) = parser.finish()?;
        publisher.push(tail);
        publisher.finish().await;
        publish_usage(
            &self.redactor,
            &self.events,
            turn,
            response.usage.clone().unwrap_or_default(),
        );
        let reasoning = self
            .redactor
            .redact_for_exit(RedactionExit::ToolResult, &response.reasoning_content);
        let reasoning_redacted = reasoning != response.reasoning_content;
        response.reasoning_content = reasoning;
        response.text = self
            .redactor
            .redact_for_exit(RedactionExit::ToolResult, &response.text);
        Ok(ChatCompletion {
            response,
            reasoning_redacted,
            reasoning_context_reset: request.reasoning_context_reset,
        })
    }
}

/// 推送一次完成的模型步骤的用量。
pub(crate) fn publish_usage(
    redactor: &Redactor,
    events: &EventBus,
    turn: &ChatTurn<'_>,
    mut usage: UsageStats,
) {
    usage.cached_tokens = usage.cached_tokens.or(usage.prompt_cache_hit_tokens);
    let session = redactor.redact_for_exit(RedactionExit::ToolResult, turn.session_id);
    let turn_id = redactor.redact_for_exit(RedactionExit::ToolResult, turn.turn_id);
    events.publish_typed(
        TOPIC_AI_STREAM_DELTA,
        &AiStreamDeltaEvent::new(&session, &turn_id, AiStreamDelta::Usage { usage }),
    );
}

/// 使用流式脱敏器发布正文和思考事件。
pub(crate) struct SafeDeltas {
    text: Option<RedactedStream>,
    reasoning: Option<RedactedStream>,
}

impl SafeDeltas {
    /// 按事件订阅状态启动增量脱敏流。
    pub(crate) fn new(redactor: &Redactor, events: &EventBus, turn: &ChatTurn<'_>) -> Self {
        let mut output = Self {
            text: None,
            reasoning: None,
        };
        if events.receiver_count() != 0 {
            let session_id = redactor.redact_for_exit(RedactionExit::ToolResult, turn.session_id);
            let turn_id = redactor.redact_for_exit(RedactionExit::ToolResult, turn.turn_id);
            let start = |reasoning| {
                RedactedStream::new(
                    redactor.clone(),
                    DeltaWriter {
                        events: events.clone(),
                        session_id: session_id.clone(),
                        turn_id: turn_id.clone(),
                        reasoning,
                    },
                )
            };
            output.text = Some(start(false));
            output.reasoning = Some(start(true));
        }
        output
    }

    /// 将解析器产出的分片交给脱敏流。
    pub(crate) fn push(&mut self, deltas: Vec<StreamDelta>) {
        for delta in deltas {
            let (worker, value) = match delta {
                StreamDelta::Text(value) => (&self.text, value),
                StreamDelta::Reasoning(value) => (&self.reasoning, value),
            };
            if let Some(worker) = worker {
                let _ = worker.input.send(Some(value));
            }
        }
    }

    /// 完成增量脱敏并等待所有分片发出。
    pub(crate) async fn finish(self) {
        let workers = [self.text, self.reasoning];
        for worker in workers.iter().flatten() {
            let _ = worker.input.send(None);
        }
        for worker in workers.into_iter().flatten() {
            let _ = worker.task.await;
        }
    }
}

// 跨分片的秘密由核心流式脱敏器识别。只有完整安全行立即推送，最后半行在正常结束时刷新。
struct RedactedStream {
    input: Sender<Option<String>>,
    task: JoinHandle<()>,
}

impl RedactedStream {
    fn new(redactor: Redactor, writer: DeltaWriter) -> Self {
        let (input, queue) = mpsc::channel();
        let task = tokio::task::spawn_blocking(move || {
            let reader = DeltaReader {
                queue,
                pending: Cursor::new(Vec::new()),
            };
            let _ = redactor.redact_reader(reader, writer);
        });
        Self { input, task }
    }
}

struct DeltaReader {
    queue: Receiver<Option<String>>,
    pending: Cursor<Vec<u8>>,
}

impl Read for DeltaReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let count = self.pending.read(buf)?;
        if count != 0 || buf.is_empty() {
            return Ok(count);
        }
        match self.queue.recv() {
            Ok(Some(value)) => {
                self.pending = Cursor::new(value.into_bytes());
                self.pending.read(buf)
            }
            Ok(None) => Ok(0),
            // 取消或失败不把残缺的敏感串当作合法输出刷新。
            Err(_) => Err(io::Error::other("模型增量流取消")),
        }
    }
}

struct DeltaWriter {
    events: EventBus,
    session_id: String,
    turn_id: String,
    reasoning: bool,
}

impl Write for DeltaWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let delta = std::str::from_utf8(buf).map_err(io::Error::other)?;
        if !delta.is_empty() {
            let delta = if self.reasoning {
                AiStreamDelta::Reasoning {
                    delta: delta.to_owned(),
                }
            } else {
                AiStreamDelta::Text {
                    delta: delta.to_owned(),
                }
            };
            self.events.publish_typed(
                TOPIC_AI_STREAM_DELTA,
                &AiStreamDeltaEvent::new(&self.session_id, &self.turn_id, delta),
            );
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
