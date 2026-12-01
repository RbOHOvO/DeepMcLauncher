//! 驱动可取消的模型流，在首段输出前允许一次重连，避免向玩家重复推送。

use std::time::Duration;

use dmc_core::security::RedactionExit;
use dmc_core::{DmcError, DmcResult};
use futures_util::StreamExt;
use tokio_util::sync::CancellationToken;

use super::error_diag;
use super::stream_deltas::SafeDeltas;
use super::{ChatTurn, LlmClient};
use crate::llm_sse::{SseParser, StreamResponse};

impl LlmClient {
    pub(super) async fn stream_once_with_pre_output_retry(
        &self,
        request: &reqwest::Request,
        revision: u64,
        turn: &ChatTurn<'_>,
        cancel: &CancellationToken,
    ) -> DmcResult<StreamResponse> {
        for attempt in 0..2 {
            let response = self.post_json_with_retry(request, revision, cancel).await?;
            let mut emitted_any = false;
            match self
                .read_stream(response, turn, cancel, &mut emitted_any)
                .await
            {
                Err(err)
                    if attempt == 0
                        && !emitted_any
                        && error_diag::is_retryable_pre_output_stream_error(&err) =>
                {
                    tokio::select! {
                        biased;
                        () = cancel.cancelled() => return Err(DmcError::cancelled("已取消模型生成")),
                        () = tokio::time::sleep(Duration::from_millis(400)) => continue,
                    }
                }
                result => return result,
            }
        }
        Err(DmcError::network("模型流式连接中断"))
    }

    async fn read_stream(
        &self,
        response: reqwest::Response,
        turn: &ChatTurn<'_>,
        cancel: &CancellationToken,
        emitted_any: &mut bool,
    ) -> DmcResult<StreamResponse> {
        let mut publisher = SafeDeltas::new(&self.redactor, &self.events, turn);
        let mut stream = response.bytes_stream();
        let mut parser = SseParser::new(cancel.clone());
        let mut deltas = Vec::new();
        while !parser.is_done() {
            let next = tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(DmcError::cancelled("已取消模型生成")),
                next = stream.next() => next,
            };
            let Some(bytes) = next else { break };
            let bytes = bytes.map_err(|err| {
                error_diag::format_transport_error("模型流式连接中断", err, &self.redactor)
            })?;
            parser
                .feed_into(&bytes, &mut deltas)
                .map_err(|err| self.redact_llm_error(err))?;
            if !deltas.is_empty() {
                *emitted_any = true;
                publisher.push(deltas.drain(..));
            }
        }
        let (response, tail) = parser.finish().map_err(|err| self.redact_llm_error(err))?;
        publisher.push(tail);
        publisher.finish().await;
        Ok(response)
    }

    fn redact_llm_error(&self, mut err: DmcError) -> DmcError {
        err.message = self
            .redactor
            .redact_for_exit(RedactionExit::ToolResult, &err.message);
        err
    }
}
