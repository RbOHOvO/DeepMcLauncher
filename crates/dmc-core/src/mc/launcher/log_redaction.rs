//! 对游戏日志应用实时全局词典与启动参数额外凭据清洗。

use std::borrow::Cow;
use std::sync::Arc;

use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::sync::mpsc;

use crate::security::{RedactionExit, Redactor};

/// 每条游戏 stdout/stderr 日志落盘与推送前必经的全局脱敏回调（INV-04）。
pub type LogRedactorFn = Arc<dyn Fn(&str) -> String + Send + Sync>;

/// 正常运行共享全局词典，并兼容独立进程启动者提供的自定义清洗回调。
pub(crate) enum GameLogRedactor {
    /// 启动器全局脱敏器。
    Shared(Arc<Redactor>),
    /// 独立启动者提供的脱敏回调。
    Callback(LogRedactorFn),
}

impl GameLogRedactor {
    pub(super) fn redact<'a>(&self, text: &'a str) -> Cow<'a, str> {
        match self {
            Self::Shared(redactor) => redactor.redact_for_exit_cow(RedactionExit::GameLog, text),
            Self::Callback(redact) => Cow::Owned(redact(text)),
        }
    }
}

const MAX_LINE: usize = 64 * 1024;
pub(super) const OVERSIZED: &str = "<REDACTED:oversized_line>";

impl GameLogRedactor {
    /// Keep the live shared dictionary available to both pipes, including launch-only tokens.
    pub(super) fn pipe_dictionary(&self, extra: &[String]) -> Arc<Redactor> {
        let dictionary = match self {
            Self::Shared(shared) => shared.clone(),
            Self::Callback(_) => Arc::new(Redactor::with_home("")),
        };
        let tokens: Vec<_> = extra.iter().map(|s| ("mc_token", s.as_str())).collect();
        dictionary.register_batch(&tokens);
        dictionary
    }
}

/// Each pipe has its own undecided byte suffix. Decode and split only decided, masked bytes.
pub(super) async fn pipe_reader_lossy<R: AsyncRead + Unpin>(
    mut reader: R,
    tx: mpsc::Sender<String>,
    dictionary: Arc<Redactor>,
) {
    let mut chunk = [0; 16 * 1024];
    let mut pending = Vec::new();
    let mut masked = Vec::new();
    let mut line = Vec::new();
    let mut oversized = false;
    loop {
        let n = match reader.read(&mut chunk).await {
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return,
        };
        pending.extend_from_slice(&chunk[..n]);
        masked.clear();
        let consumed = dictionary.replace_registered_prefix(&pending, n == 0, &mut masked);
        pending.drain(..consumed);
        for piece in masked.split_inclusive(|b| *b == b'\n') {
            let body = piece.strip_suffix(b"\n").unwrap_or(piece);
            if line.len() + body.len() > MAX_LINE {
                oversized = true;
                line.clear();
            }
            if !oversized {
                line.extend_from_slice(body);
            }
            if piece.ends_with(b"\n") {
                if tx.send(decode_line(&line, oversized)).await.is_err() {
                    return;
                }
                line.clear();
                oversized = false;
            }
        }
        if n == 0 {
            if oversized || !line.is_empty() {
                let _ = tx.send(decode_line(&line, oversized)).await;
            }
            return;
        }
    }
}

fn decode_line(bytes: &[u8], oversized: bool) -> String {
    if oversized {
        OVERSIZED.to_owned()
    } else {
        String::from_utf8_lossy(bytes.strip_suffix(b"\r").unwrap_or(bytes)).into_owned()
    }
}
