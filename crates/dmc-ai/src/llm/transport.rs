//! 发送模型 HTTP 请求，统一处理鉴权头、可取消的重试退避与脱敏网络错误。

use dmc_core::{AiProfileMeta, DmcError, DmcResult, RedactedSecret};
use tokio_util::sync::CancellationToken;

use super::{error_diag, LlmClient};
use crate::profile_credentials::completion_url;

impl LlmClient {
    /// 字符串所有权一次移交给 HTTP 正文；缓冲正文的请求副本仅共享字节，重试时无需重新拷贝长上下文。
    pub(super) fn build_http_request(
        &self,
        profile: &AiProfileMeta,
        api_key: Option<&RedactedSecret>,
        encoded: String,
    ) -> DmcResult<reqwest::Request> {
        let url = completion_url(&profile.base_url)?;
        let mut builder = self.client.post(url);
        if let Some(key) = api_key
            .map(RedactedSecret::expose_secret)
            .filter(|key| !key.is_empty())
        {
            builder = builder.bearer_auth(key);
        }
        builder
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(encoded)
            .build()
            .map_err(|err| {
                error_diag::format_transport_error("无法构造模型请求", err, &self.redactor)
            })
    }

    pub(super) async fn post_json_with_retry(
        &self,
        request: &reqwest::Request,
        revision: u64,
        cancel: &CancellationToken,
    ) -> DmcResult<reqwest::Response> {
        for attempt in 0..error_diag::MAX_REQUEST_ATTEMPTS {
            // 退避期间玩家可能登记新凭据。以前的已编码正文只有在同一词典修订下才能再次发送。
            if self.redactor.revision() != revision {
                return Err(DmcError::invalid_params(
                    "脱敏状态已变化，请重新组装模型请求",
                ));
            }
            let req = request
                .try_clone()
                .ok_or_else(|| DmcError::internal("模型请求正文无法复用"))?;
            let sent = tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(DmcError::cancelled("已取消模型生成")),
                res = self.client.execute(req) => res,
            };
            match sent {
                Ok(resp) if resp.status().is_success() => return Ok(resp),
                Ok(resp) => {
                    let status = resp.status().as_u16();
                    let retry_after = resp
                        .headers()
                        .get(reqwest::header::RETRY_AFTER)
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_owned);
                    if error_diag::is_retryable_status(status)
                        && attempt + 1 < error_diag::MAX_REQUEST_ATTEMPTS
                    {
                        let wait = error_diag::retry_delay(attempt, retry_after.as_deref());
                        tokio::select! {
                            biased;
                            () = cancel.cancelled() => return Err(DmcError::cancelled("已取消模型生成")),
                            () = tokio::time::sleep(wait) => continue,
                        }
                    }
                    return Err(error_diag::format_http_error(resp, &self.redactor, cancel).await);
                }
                Err(_) if attempt + 1 < error_diag::MAX_REQUEST_ATTEMPTS => {
                    let wait = error_diag::retry_delay(attempt, None);
                    tokio::select! {
                        biased;
                        () = cancel.cancelled() => return Err(DmcError::cancelled("已取消模型生成")),
                        () = tokio::time::sleep(wait) => continue,
                    }
                }
                Err(err) => {
                    return Err(error_diag::format_transport_error(
                        "无法连接模型服务",
                        err,
                        &self.redactor,
                    ));
                }
            }
        }
        Err(DmcError::network("无法连接模型服务"))
    }
}
