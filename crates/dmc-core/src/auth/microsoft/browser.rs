//! One-shot browser login with a loopback callback, PKCE S256 and state validation.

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

use super::token_chain::OAuthError;
use super::{MicrosoftAuthProvider, MicrosoftLoginOutcome, SCOPE};
use crate::auth::cancellable;
use crate::error::{DmcError, DmcResult};
use crate::types::RedactedSecret;

const LOGIN_TIMEOUT: Duration = Duration::from_secs(300);
const CONNECTION_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_REQUEST_BYTES: usize = 8192;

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
    /// Open this URL in the system browser and avoid logging the one-time state.
    pub fn authorization_url(&self) -> &Url {
        &self.authorization_url
    }

    /// Wait for one callback, close the listener, then redeem the code and fetch the profile.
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

        let result = callback_code(query, state.expose_secret());
        drop(listener);
        let (status, message) = if result.is_ok() {
            ("200 OK", "微软授权已收到，请返回启动器。")
        } else {
            ("400 Bad Request", "微软授权回调无效，请返回启动器重试。")
        };
        reply(&mut stream, status, message).await;
        return result;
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

fn callback_code(query: &str, expected_state: &str) -> DmcResult<RedactedSecret> {
    let mut state = None;
    let mut code = None;
    let mut error = false;
    for (key, value) in form_urlencoded::parse(query.as_bytes()) {
        match key.as_ref() {
            "state" if state.is_some() => return Err(invalid_state()),
            "state" => state = Some(value),
            "code" if code.is_some() => return Err(invalid_callback()),
            "code" => code = Some(RedactedSecret::new(value.into_owned())),
            "error" => error = true,
            _ => {}
        }
    }
    if state.as_deref() != Some(expected_state) {
        return Err(invalid_state());
    }
    if error {
        return Err(DmcError::auth_failed(
            "微软浏览器授权被拒绝或未完成，请重新登录。",
        ));
    }
    code.filter(|code| !code.expose_secret().is_empty())
        .ok_or_else(invalid_callback)
}

fn invalid_state() -> DmcError {
    DmcError::auth_failed("微软登录回调的 state 校验失败，请重新登录。")
}

fn invalid_callback() -> DmcError {
    DmcError::auth_failed("微软登录回调缺少有效的授权码，请重新登录。")
}

async fn reply(stream: &mut TcpStream, status: &str, message: &str) {
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{message}",
        message.len(),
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
