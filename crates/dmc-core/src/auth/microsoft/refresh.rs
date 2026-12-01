//! 按账号锁定已保存的微软凭据，为启动复用有效令牌或静默续期。

use async_trait::async_trait;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use chrono::Utc;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::token_errors::OAuthError;
use super::{MicrosoftAuthProvider, MicrosoftLoginOutcome, SCOPE};
use crate::auth::{
    account_uuid, cancellable, credential_key, load_credentials_compat, AuthCredentials,
};
use crate::error::{DmcError, DmcResult};
use crate::traits::AuthProvider;
use crate::types::{AccountKind, AccountRecord, LaunchAuthTokens, RedactedSecret};

/// 令牌到期前提前 30 秒触发静默刷新，防止卡在过期临界点启动游戏后进服立刻报会话无效。
const REFRESH_SKEW_SECONDS: i64 = 30;

impl MicrosoftAuthProvider {
    /// 使用已保存的 `refresh_token` 在后台静默续期微软与 Minecraft 登录令牌（无需弹出浏览器）。
    pub async fn refresh(
        &self,
        account: &AccountRecord,
        refresh_token: &RedactedSecret,
        cancel: CancellationToken,
    ) -> DmcResult<MicrosoftLoginOutcome> {
        cancellable(&cancel, async {
            credential_key(account, self.kind())?;
            let oauth = self
                .exchange_oauth(&[
                    ("client_id", self.client_id()?),
                    ("grant_type", "refresh_token"),
                    ("refresh_token", refresh_token.expose_secret()),
                    ("scope", SCOPE),
                ])
                .await
                .map_err(OAuthError::into_error)?;
            self.minecraft_login(oauth, Some((account, refresh_token)))
                .await
        })
        .await
    }
}

#[async_trait]
impl AuthProvider for MicrosoftAuthProvider {
    fn kind(&self) -> AccountKind {
        AccountKind::Microsoft
    }

    async fn refresh_or_prepare_launch(
        &self,
        account: &AccountRecord,
        cancel: CancellationToken,
    ) -> DmcResult<LaunchAuthTokens> {
        let key = credential_key(account, self.kind())?;
        let uuid = account_uuid(&account.uuid)?;
        let (_guard, username, access_token, refresh_token, expires_at) =
            cancellable(&cancel, async {
                let guard = self.refresh_locks.lock(key).await;
                let Some(AuthCredentials::Microsoft {
                    profile_id,
                    username,
                    access_token,
                    refresh_token,
                    expires_at,
                }) = load_credentials_compat(self.credentials.as_ref(), account, key).await?
                else {
                    return Err(DmcError::auth_failed("找不到微软登录凭据，请重新登录。"));
                };
                if profile_id != uuid
                    || username.trim().is_empty()
                    || username.chars().any(char::is_control)
                {
                    return Err(DmcError::auth_failed(
                        "微软登录凭据与角色不匹配，请重新登录。",
                    ));
                }
                Ok((guard, username, access_token, refresh_token, expires_at))
            })
            .await?;

        if !access_token.expose_secret().is_empty()
            && expires_at > Utc::now().timestamp() + REFRESH_SKEW_SECONDS
        {
            return Ok(launch_tokens(
                username,
                uuid,
                access_token.expose_secret().to_owned(),
                account
                    .ms_client_id
                    .clone()
                    .or_else(|| self.client_id.clone()),
            ));
        }
        let outcome = self.refresh(account, &refresh_token, cancel).await?;
        self.credentials.save(key, &outcome.credentials()).await?;
        Ok(outcome.tokens)
    }
}

pub(super) fn launch_tokens(
    username: String,
    uuid: Uuid,
    access_token: String,
    client_id: Option<String>,
) -> LaunchAuthTokens {
    let xuid = extract_jwt_xuid(&access_token);
    LaunchAuthTokens {
        username,
        uuid: uuid.simple().to_string(),
        access_token,
        user_type: "msa".to_owned(),
        xuid,
        client_id,
        extra_jvm_args: Vec::new(),
    }
}

/// 从 Minecraft Services 返回的 JWT 载荷提取非敏感 `xuid`（非 JWT 或缺少字段时返回 `None`）。
fn extract_jwt_xuid(token: &str) -> Option<String> {
    let payload_b64 = token.split('.').nth(1)?;
    let decoded = URL_SAFE_NO_PAD
        .decode(payload_b64.trim_end_matches('='))
        .ok()?;
    let value: serde_json::Value = serde_json::from_slice(&decoded).ok()?;
    value
        .get("xuid")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric()))
        .map(str::to_owned)
}
