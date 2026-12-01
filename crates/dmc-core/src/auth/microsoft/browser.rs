//! 微软 OAuth 2.0 本机回环浏览器登录（RFC 7636 PKCE `S256` 挑战 + 一次性 `state` 防伪校验）。
//!
//! 启动器在 `127.0.0.1:0` 临时开启回环监听并引导系统浏览器完成微软登录：
//! - 采用 PKCE `S256` 动态校验码，无需在桌面客户端内存放任何应用密钥即可防止授权码被本机恶意进程截获冒用；
//! - 若遇到浏览器预取、`favicon` 或伪造 `state` 的本机误访问，仅对该单个 TCP 连接返回 `400`/`404` 并继续监听，绝不误中断玩家正在进行的登录流程。

use std::time::Duration;

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use rand::{rngs::OsRng, RngCore};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::{timeout, timeout_at, Instant};
use tokio_util::sync::CancellationToken;
use url::{form_urlencoded, Url};
use zeroize::Zeroizing;

use super::token_errors::OAuthError;
use super::{MicrosoftAuthProvider, MicrosoftLoginOutcome, SCOPE};
use crate::auth::cancellable;
use crate::error::{DmcError, DmcResult};
use crate::types::RedactedSecret;

const LOGIN_TIMEOUT: Duration = Duration::from_secs(300);
const CONNECTION_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_REQUEST_BYTES: usize = 8192;

enum CallbackDecision {
    /// 缺失、重复或不匹配 `state`：仅拒绝当前单条连接（回 HTTP 400）并继续监听，防止误触请求搅黄正常登录。
    IgnoreUnmatchedState,
    /// 命中本次会话唯一的 `state`：立即关闭监听端口并带着授权码或用户拒绝错误结束等待。
    Matched(DmcResult<RedactedSecret>),
}

/// 正在等待玩家在系统浏览器完成授权的一次性微软回环登录会话。
pub struct MicrosoftBrowserLogin {
    provider: MicrosoftAuthProvider,
    listener: TcpListener,
    authorization_url: Url,
    redirect_uri: String,
    verifier: RedactedSecret,
    state: RedactedSecret,
    deadline: Instant,
}

impl MicrosoftAuthProvider {
    /// 绑定本机随机回环端口、生成 PKCE `S256` 校验对与随机 `state`，准备一次浏览器正版登录。
    pub async fn begin_browser_login(&self) -> DmcResult<MicrosoftBrowserLogin> {
        let client_id = self.client_id()?;
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.map_err(|_| {
            DmcError::auth_failed("无法打开微软登录回调端口。").with_hint("请改用设备码登录。")
        })?;
        let address = listener
            .local_addr()
            .map_err(|_| DmcError::auth_failed("无法获取微软登录回调地址。"))?;
        let redirect_uri = format!("http://{address}/");
        let verifier = random_secret()?;
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.expose_secret().as_bytes()));
        let state = random_secret()?;
        let mut authorization_url = self.endpoints.authorize.clone();
        authorization_url.query_pairs_mut().extend_pairs([
            ("client_id", client_id),
            ("response_type", "code"),
            ("response_mode", "query"),
            ("redirect_uri", &redirect_uri),
            ("scope", SCOPE),
            ("code_challenge_method", "S256"),
            ("code_challenge", &challenge),
            ("state", state.expose_secret()),
            ("prompt", "select_account"),
        ]);

        Ok(MicrosoftBrowserLogin {
            provider: self.clone(),
            listener,
            authorization_url,
            redirect_uri,
            verifier,
            state,
            deadline: Instant::now() + LOGIN_TIMEOUT,
        })
    }
}

impl MicrosoftBrowserLogin {
    /// 返回需在系统默认浏览器中打开的微软授权 URL（切勿写入明文日志，因其查询串含一次性 `state`）。
    pub fn authorization_url(&self) -> &Url {
        &self.authorization_url
    }

    /// 等待携带匹配 `state` 的回环回调，收到后立即关闭本地监听端口并跑完 OAuth -> Xbox -> Minecraft 换票全链路。
    pub async fn complete(self, cancel: CancellationToken) -> DmcResult<MicrosoftLoginOutcome> {
        cancellable(&cancel, async {
            let code = timeout_at(self.deadline, receive_code(self.listener, &self.state))
                .await
                .map_err(|_| DmcError::auth_failed("等待微软浏览器授权超时，请重新登录。"))??;
            let oauth = self
                .provider
                .exchange_oauth(&[
                    ("client_id", self.provider.client_id()?),
                    ("grant_type", "authorization_code"),
                    ("code", code.expose_secret()),
                    ("code_verifier", self.verifier.expose_secret()),
                    ("redirect_uri", &self.redirect_uri),
                ])
                .await
                .map_err(OAuthError::into_error)?;
            self.provider.minecraft_login(oauth, None).await
        })
        .await
    }
}

fn random_secret() -> DmcResult<RedactedSecret> {
    let mut bytes = Zeroizing::new([0; 32]);
    OsRng
        .try_fill_bytes(&mut *bytes)
        .map_err(|_| DmcError::internal("无法生成微软登录所需的安全随机数。"))?;
    Ok(RedactedSecret::new(URL_SAFE_NO_PAD.encode(*bytes)))
}

async fn receive_code(listener: TcpListener, state: &RedactedSecret) -> DmcResult<RedactedSecret> {
    loop {
        let (mut stream, _) = listener
            .accept()
            .await
            .map_err(|_| DmcError::auth_failed("无法接收微软浏览器授权回调。"))?;
        let Ok(Some(target)) = timeout(CONNECTION_TIMEOUT, request_target(&mut stream)).await
        else {
            continue;
        };

        let (path, query) = target.split_once('?').unwrap_or((&target, ""));
        if path != "/" {
            reply(&mut stream, "404 Not Found", "页面不存在。").await;
            continue;
        }

        match evaluate_callback(query, state.expose_secret()) {
            CallbackDecision::IgnoreUnmatchedState => {
                reply(
                    &mut stream,
                    "400 Bad Request",
                    "微软授权回调无效，请返回启动器重试。",
                )
                .await;
                continue;
            }
            CallbackDecision::Matched(result) => {
                drop(listener);
                let (status, message) = if result.is_ok() {
                    ("200 OK", "微软授权已收到，请返回启动器。")
                } else {
                    (
                        "400 Bad Request",
                        "微软浏览器授权未完成，请返回启动器重试。",
                    )
                };
                reply(&mut stream, status, message).await;
                return result;
            }
        }
    }
}

async fn request_target(stream: &mut TcpStream) -> Option<Zeroizing<String>> {
    let mut bytes = Zeroizing::new([0; MAX_REQUEST_BYTES]);
    let mut length = 0;
    while length < bytes.len() {
        let read = stream.read(&mut bytes[length..]).await.ok()?;
        if read == 0 {
            return None;
        }
        length += read;
        if bytes[..length]
            .windows(4)
            .any(|window| window == b"\r\n\r\n")
        {
            let header = std::str::from_utf8(&bytes[..length]).ok()?;
            let mut request = header.split_once("\r\n")?.0.split(' ');
            let (Some("GET"), Some(target), Some("HTTP/1.1" | "HTTP/1.0"), None) = (
                request.next(),
                request.next(),
                request.next(),
                request.next(),
            ) else {
                return None;
            };
            return Some(Zeroizing::new(target.to_owned()));
        }
    }
    None
}

fn evaluate_callback(query: &str, expected_state: &str) -> CallbackDecision {
    let mut state = None;
    let mut code = None;
    let mut duplicate_code = false;
    let mut error = false;
    for (key, value) in form_urlencoded::parse(query.as_bytes()) {
        match key.as_ref() {
            "state" if state.is_some() => return CallbackDecision::IgnoreUnmatchedState,
            "state" => state = Some(value),
            "code" if code.is_some() => duplicate_code = true,
            "code" => code = Some(RedactedSecret::new(value.into_owned())),
            "error" => error = true,
            _ => {}
        }
    }
    if state.as_deref() != Some(expected_state) {
        return CallbackDecision::IgnoreUnmatchedState;
    }
    if duplicate_code {
        return CallbackDecision::Matched(Err(invalid_callback()));
    }
    if error {
        return CallbackDecision::Matched(Err(DmcError::auth_failed(
            "微软浏览器授权被拒绝或未完成，请重新登录。",
        )));
    }
    CallbackDecision::Matched(
        code.filter(|code| !code.expose_secret().is_empty())
            .ok_or_else(invalid_callback),
    )
}

#[cfg(test)]
fn callback_code(query: &str, expected_state: &str) -> DmcResult<RedactedSecret> {
    match evaluate_callback(query, expected_state) {
        CallbackDecision::IgnoreUnmatchedState => Err(DmcError::auth_failed(
            "微软登录回调的 state 校验失败，请重新登录。",
        )),
        CallbackDecision::Matched(result) => result,
    }
}

fn invalid_callback() -> DmcError {
    DmcError::auth_failed("微软登录回调缺少有效的授权码，请重新登录。")
}

async fn reply(stream: &mut TcpStream, status: &str, message: &str) {
    let ok = status.starts_with("200");
    let accent = if ok { "#2E5BFF" } else { "#C53030" };
    let title = if ok {
        "微软授权已收到"
    } else {
        "微软授权未完成"
    };
    let sub = if ok {
        "可以关闭此标签页，返回 DeepMinecraft 查看账号状态。"
    } else {
        message
    };
    let html = format!(
        "<!doctype html><html lang=\"zh-CN\"><head><meta charset=\"utf-8\"><title>{title} · DeepMinecraft</title>\
         <style>body{{margin:0;min-height:100vh;display:grid;place-items:center;background:#F4F0E8;color:#151413;\
         font-family:-apple-system,BlinkMacSystemFont,'PingFang SC','Segoe UI',sans-serif}}\
         main{{max-width:420px;padding:28px 30px;background:#FAF7F1;border:1.5px solid #151413;border-top:4px solid {accent};border-radius:6px}}\
         .k{{font:700 11px/1 ui-monospace,monospace;letter-spacing:.12em;color:{accent};margin-bottom:10px}}\
         h1{{margin:0 0 8px;font-size:21px;font-weight:800}}p{{margin:0;font-size:14px;line-height:1.6;color:#58544E}}</style></head>\
         <body><main><div class=\"k\">DEEPMINECRAFT · MICROSOFT AUTH</div><h1>{title}</h1><p>{sub}</p></main></body></html>"
    );
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Security-Policy: default-src 'none'; style-src 'unsafe-inline'\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{html}",
        html.len(),
    );
    let _ = timeout(CONNECTION_TIMEOUT, stream.write_all(response.as_bytes())).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorCode;

    #[test]
    fn callback_requires_one_matching_state_before_it_can_return_a_code() {
        let code = callback_code("code=mock%2Bcode&state=expected", "expected").unwrap();
        assert_eq!(code.expose_secret(), "mock+code");
        for query in [
            "code=mock",
            "state=wrong&code=mock",
            "state=expected&state=expected&code=mock",
        ] {
            assert!(matches!(
                evaluate_callback(query, "expected"),
                CallbackDecision::IgnoreUnmatchedState
            ));
            let error = callback_code(query, "expected").unwrap_err();
            assert_eq!(error.code, ErrorCode::AuthFailed);
            assert!(error.message.contains("state 校验失败"));
        }
        for query in [
            "state=expected&code=one&code=two",
            "state=expected&code=",
            "state=expected&error=access_denied&code=mock",
        ] {
            assert_eq!(
                callback_code(query, "expected").unwrap_err().code,
                ErrorCode::AuthFailed
            );
        }
    }
}
