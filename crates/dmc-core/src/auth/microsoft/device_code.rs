//! 微软 OAuth 2.0 设备码登录（RFC 8628）：适合无图形浏览器环境或手机扫码辅助授权。
//!
//! 先向微软申请一次性短验证码 `user_code` 与验证网址 `verification_uri` 供界面展示；随后在后台按服务端下发的
//! `interval` 礼貌轮询授权结果（遇 `slow_down` 自动累加 +5s、遇超时自动指数退避），直至授权完成、取消或设备码到期。

use std::time::Duration;

use serde::Deserialize;
use tokio::time::{sleep, timeout_at, Instant};
use tokio_util::sync::CancellationToken;
use url::Url;

use super::token_chain::OAuthToken;
use super::token_errors::{oauth_error, OAuthError};
use super::{MicrosoftAuthProvider, MicrosoftLoginOutcome, SCOPE};
use crate::auth::{cancellable, json, secure_endpoint, send};
use crate::error::{DmcError, DmcResult};
use crate::types::RedactedSecret;

const DEVICE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";

/// 正在等待玩家在任意设备浏览器输入 `user_code` 完成授权的设备码会话。
pub struct MicrosoftDeviceLogin {
    provider: MicrosoftAuthProvider,
    device_code: RedactedSecret,
    deadline: Instant,
    display: MicrosoftDeviceCode,
}

/// 面向前端展示给玩家的微软设备码信息（不含敏感 `device_code` 交换凭据）。
#[derive(Debug, Clone)]
pub struct MicrosoftDeviceCode {
    /// 玩家需要在验证页面输入的一次性短验证码（如 `ABCD-EFGH`）。
    pub user_code: String,
    /// 微软官方验证页面 URL（已强校验为 HTTPS 或本机回环）。
    pub verification_uri: Url,
    /// 设备码总有效秒数。
    pub expires_in: u64,
    /// 服务端建议的轮询间隔秒数（最低兜底 5 秒）。
    pub interval: u64,
}

impl MicrosoftAuthProvider {
    /// 向微软发起设备码申请，返回可展示的短验证码与待轮询的 `MicrosoftDeviceLogin` 会话。
    pub async fn begin_device_login(
        &self,
        cancel: CancellationToken,
    ) -> DmcResult<MicrosoftDeviceLogin> {
        cancellable(&cancel, async {
            let client_id = self.client_id()?;
            let started_at = Instant::now();
            let response = send(
                self.http_client()
                    .post(self.endpoints.device_code.clone())
                    .form(&[("client_id", client_id), ("scope", SCOPE)]),
                "微软设备码申请",
            )
            .await?;
            if !response.status().is_success() {
                return Err(oauth_error(response, "微软设备码申请").await.into_error());
            }
            let code: DeviceCodeResponse = json(response, "微软设备码申请").await?;
            let deadline = started_at
                .checked_add(Duration::from_secs(code.expires_in))
                .filter(|deadline| *deadline > Instant::now())
                .ok_or_else(|| OAuthError::Expired.into_error())?;
            if code.device_code.is_empty()
                || code.user_code.is_empty()
                || !secure_endpoint(&code.verification_uri)
            {
                return Err(DmcError::auth_failed("微软返回的设备码信息不完整。"));
            }

            Ok(MicrosoftDeviceLogin {
                provider: self.clone(),
                device_code: RedactedSecret::new(code.device_code),
                deadline,
                display: MicrosoftDeviceCode {
                    user_code: code.user_code,
                    verification_uri: code.verification_uri,
                    expires_in: code.expires_in,
                    interval: code.interval.filter(|value| *value > 0).unwrap_or(5),
                },
            })
        })
        .await
    }
}

impl MicrosoftDeviceLogin {
    /// 获取需展示给玩家填写的 `user_code` 与验证网址。
    pub fn code(&self) -> &MicrosoftDeviceCode {
        &self.display
    }

    /// 异步轮询等待玩家完成设备码授权，成功后自动走完 Xbox -> XSTS -> Minecraft 正版档案校验并消费会话。
    pub async fn complete(self, cancel: CancellationToken) -> DmcResult<MicrosoftLoginOutcome> {
        let oauth = cancellable(&cancel, async {
            timeout_at(self.deadline, self.poll())
                .await
                .map_err(|_| OAuthError::Expired.into_error())?
        })
        .await?;
        cancellable(&cancel, self.provider.minecraft_login(oauth, None)).await
    }

    async fn poll(&self) -> DmcResult<OAuthToken> {
        let client_id = self.provider.client_id()?;
        let mut interval = self.display.interval;
        loop {
            sleep(Duration::from_secs(interval)).await;
            if Instant::now() >= self.deadline {
                return Err(OAuthError::Expired.into_error());
            }
            match self
                .provider
                .exchange_oauth(&[
                    ("client_id", client_id),
                    ("grant_type", DEVICE_GRANT),
                    ("device_code", self.device_code.expose_secret()),
                ])
                .await
            {
                Ok(token) => return Ok(token),
                Err(OAuthError::Pending) => {}
                Err(OAuthError::SlowDown) => interval = interval.saturating_add(5),
                Err(OAuthError::Timeout) => interval = interval.saturating_mul(2),
                Err(error) => return Err(error.into_error()),
            }
        }
    }
}

#[derive(Deserialize)]
struct DeviceCodeResponse {
    device_code: String,
    user_code: String,
    verification_uri: Url,
    expires_in: u64,
    interval: Option<u64>,
}
