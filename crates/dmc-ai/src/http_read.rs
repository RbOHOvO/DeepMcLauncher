//! 带累计字节预算、截止时间与取消令牌的 HTTP 响应流式读取辅助。

use reqwest::Response;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

/// 有界流式读取失败原因。
#[derive(Debug)]
pub(crate) enum BoundedReadError {
    /// 调用被取消。
    Cancelled,
    /// 超过截止时间。
    Timeout,
    /// 响应正文超过允许的字节上限（在扩容前拦截）。
    TooLarge,
    /// 底层网络传输错误。
    Transport(String),
}

/// 在截止时间与取消令牌保护下分块读取 HTTP 响应体，扩容前强制校验 `max_bytes` 上限。
pub(crate) async fn read_response_bounded(
    mut resp: Response,
    max_bytes: usize,
    deadline: Instant,
    cancel: &CancellationToken,
) -> Result<Vec<u8>, BoundedReadError> {
    let mut buf = Vec::new();
    loop {
        let next = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(BoundedReadError::Cancelled),
            res = tokio::time::timeout_at(deadline, resp.chunk()) => {
                res.map_err(|_| BoundedReadError::Timeout)?
                   .map_err(|err| BoundedReadError::Transport(err.to_string()))?
            }
        };
        let Some(chunk) = next else {
            return Ok(buf);
        };
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err(BoundedReadError::TooLarge);
        }
        buf.extend_from_slice(&chunk);
    }
}

/// Why a bounded preview stopped. Only EOF proves the body was complete.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PreviewStatus {
    Complete,
    BudgetTruncated,
    TimedOut,
    TransportError,
    Cancelled,
}

pub(crate) struct Preview {
    pub bytes: Vec<u8>,
    pub status: PreviewStatus,
}

impl Preview {
    /// A web tool can return a deliberately clipped body, but must surface a broken transfer.
    pub fn into_web_body(self) -> dmc_core::DmcResult<(Vec<u8>, bool)> {
        use dmc_core::DmcError;
        match self.status {
            PreviewStatus::Complete => Ok((self.bytes, false)),
            PreviewStatus::BudgetTruncated => Ok((self.bytes, true)),
            PreviewStatus::TimedOut => Err(DmcError::network("读取网页正文超时。")),
            PreviewStatus::TransportError => Err(DmcError::network("网页正文传输中断。")),
            PreviewStatus::Cancelled => Err(DmcError::cancelled("已取消网页读取。")),
        }
    }
}

/// Read one more chunk at an exact boundary to distinguish EOF from budget clipping.
pub(crate) async fn read_response_preview(
    mut resp: Response,
    max_bytes: usize,
    deadline: Instant,
    cancel: &CancellationToken,
) -> Preview {
    let mut bytes = Vec::new();
    let status = loop {
        let chunk = tokio::select! {
            biased;
            () = cancel.cancelled() => break PreviewStatus::Cancelled,
            res = tokio::time::timeout_at(deadline, resp.chunk()) => match res {
                Ok(Ok(Some(chunk))) => chunk,
                Ok(Ok(None)) => break PreviewStatus::Complete,
                Ok(Err(err)) if err.is_timeout() => break PreviewStatus::TimedOut,
                Ok(Err(_)) => break PreviewStatus::TransportError,
                Err(_) => break PreviewStatus::TimedOut,
            }
        };
        let remaining = max_bytes - bytes.len();
        bytes.extend_from_slice(&chunk[..chunk.len().min(remaining)]);
        if chunk.len() > remaining {
            break PreviewStatus::BudgetTruncated;
        }
    };
    Preview { bytes, status }
}

#[cfg(test)]
mod tests;
