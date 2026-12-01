//! 跨分片流式脱敏管道与实时用量事件推送。

use std::io::{self, Cursor, Read, Write};
use std::sync::mpsc::{self, Receiver, Sender};

use dmc_core::security::{RedactionExit, Redactor};
use dmc_core::{EventBus, TOPIC_AI_STREAM_DELTA};
use serde::Serialize;
use tokio::task::JoinHandle;

use super::{ChatTurn, UsageStats};
use crate::llm_sse::StreamDelta;
use crate::{AiStreamDelta, AiStreamDeltaEvent};

/// 零堆分配的流式正文/思考事件借用序列化载体，与 `AiStreamDeltaEvent` 字段结构完全一致。
#[derive(Serialize)]
struct BorrowedTextDelta<'a> {
    session_id: &'a str,
    turn_id: &'a str,
    kind: &'static str,
    delta: &'a str,
}

/// 推送一次完成的模型步骤的用量。
pub(crate) fn publish_usage(
    redactor: &Redactor,
    events: &EventBus,
    turn: &ChatTurn<'_>,
    mut usage: UsageStats,
) {
    if events.receiver_count() == 0 {
        return;
    }
    usage.cached_tokens = usage.cached_tokens.or(usage.prompt_cache_hit_tokens);
    let session = redactor.redact_for_exit(RedactionExit::ToolResult, turn.session_id);
    let turn_id = redactor.redact_for_exit(RedactionExit::ToolResult, turn.turn_id);
    events.publish_typed(
        TOPIC_AI_STREAM_DELTA,
        &AiStreamDeltaEvent::new(&session, &turn_id, AiStreamDelta::Usage { usage }),
    );
}

/// 使用流式脱敏器发布正文和思考事件。
pub(crate) struct SafeDeltas<'a> {
    redactor: &'a Redactor,
    writer: Option<DeltaWriter>,
    text: Option<RedactedStream>,
    reasoning: Option<RedactedStream>,
}

impl<'a> SafeDeltas<'a> {
    /// 固定本次请求的订阅状态和脱敏标识；每个通道首次收到内容时才启动阻塞读者。
    pub(crate) fn new(redactor: &'a Redactor, events: &EventBus, turn: &ChatTurn<'_>) -> Self {
        let writer = (events.receiver_count() != 0).then(|| DeltaWriter {
            events: events.clone(),
            session_id: redactor.redact_for_exit(RedactionExit::ToolResult, turn.session_id),
            turn_id: redactor.redact_for_exit(RedactionExit::ToolResult, turn.turn_id),
            reasoning: false,
        });
        Self {
            redactor,
            writer,
            text: None,
            reasoning: None,
        }
    }

    /// 在独立通道中按序传递分片，跨分片秘密由同一读者连续清洗。
    pub(crate) fn push(&mut self, deltas: impl IntoIterator<Item = StreamDelta>) {
        let Some(writer) = &self.writer else { return };
        for delta in deltas {
            let (slot, reasoning, value) = match delta {
                StreamDelta::Text(value) => (&mut self.text, false, value),
                StreamDelta::Reasoning(value) => (&mut self.reasoning, true, value),
            };
            let worker = slot.get_or_insert_with(|| {
                RedactedStream::new(
                    self.redactor.clone(),
                    DeltaWriter {
                        reasoning,
                        ..writer.clone()
                    },
                )
            });
            let _ = worker.input.send(Some(value));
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

#[derive(Clone)]
struct DeltaWriter {
    events: EventBus,
    session_id: String,
    turn_id: String,
    reasoning: bool,
}

impl Write for DeltaWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let delta = std::str::from_utf8(buf).map_err(io::Error::other)?;
        if !delta.is_empty() && self.events.receiver_count() != 0 {
            let payload = BorrowedTextDelta {
                session_id: &self.session_id,
                turn_id: &self.turn_id,
                kind: if self.reasoning { "reasoning" } else { "text" },
                delta,
            };
            self.events.publish_typed(TOPIC_AI_STREAM_DELTA, &payload);
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
