//! Requests a Microsoft device code and polls for authorization until its deadline.

use std::time::Duration;

use serde::Deserialize;
use tokio::time::{sleep, timeout_at, Instant};
use tokio_util::sync::CancellationToken;
use url::Url;

use super::token_chain::{oauth_error, OAuthError, OAuthToken};
use super::{MicrosoftAuthProvider, MicrosoftLoginOutcome, SCOPE};
use crate::auth::{cancellable, json, secure_endpoint, send};
use crate::error::{DmcError, DmcResult};
use crate::types::RedactedSecret;

const DEVICE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";

pub struct MicrosoftDeviceLogin {
    provider: MicrosoftAuthProvider,
    device_code: RedactedSecret,
    deadline: Instant,
    display: MicrosoftDeviceCode,
}

#[derive(Debug, Clone)]
pub struct MicrosoftDeviceCode {
    pub user_code: String,
    pub verification_uri: Url,
    pub expires_in: u64,
    pub interval: u64,
}

impl MicrosoftAuthProvider {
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
    pub fn code(&self) -> &MicrosoftDeviceCode {
        &self.display
    }

    /// Poll asynchronously after displaying the device code. The session is consumed.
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
