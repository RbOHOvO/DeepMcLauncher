//! Microsoft OAuth, Xbox Live, and Minecraft profile authentication.
//! 微软双模式（PKCE 浏览器回调 + 设备码）与令牌链鉴权：按 `cred_key` 分桶并发锁并支持代理客户端热替换。

use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use chrono::Utc;
use reqwest::{Client, ClientBuilder};
use tokio_util::sync::CancellationToken;
use url::Url;
use uuid::Uuid;

use super::{
    account_uuid, auth_client, cancellable, credential_key, load_credentials_compat,
    secure_endpoint, AuthClientBuilderFactory, AuthCredentialStore, AuthCredentials,
    KeyedRefreshLocks,
};
use crate::error::{DmcError, DmcResult};
use crate::traits::AuthProvider;
use crate::types::{AccountKind, AccountRecord, LaunchAuthTokens, RedactedSecret};

mod browser;
mod device_code;
mod token_chain;

pub use browser::MicrosoftBrowserLogin;
pub use device_code::{MicrosoftDeviceCode, MicrosoftDeviceLogin};
use token_chain::OAuthError;

const SCOPE: &str = "XboxLive.signin offline_access";
const REFRESH_SKEW_SECONDS: i64 = 30;

#[derive(Debug, Clone)]
pub struct MicrosoftEndpoints {
    pub authorize: Url,
    pub device_code: Url,
    pub token: Url,
    pub xbox_live: Url,
    pub xsts: Url,
    pub minecraft_login: Url,
    pub minecraft_profile: Url,
}

impl Default for MicrosoftEndpoints {
    fn default() -> Self {
        fn endpoint(value: &str) -> Url {
            Url::parse(value).expect("valid Microsoft endpoint constant")
        }

        Self {
            authorize: endpoint(
                "https://login.microsoftonline.com/consumers/oauth2/v2.0/authorize",
            ),
            device_code: endpoint(
                "https://login.microsoftonline.com/consumers/oauth2/v2.0/devicecode",
            ),
            token: endpoint("https://login.microsoftonline.com/consumers/oauth2/v2.0/token"),
            xbox_live: endpoint("https://user.auth.xboxlive.com/user/authenticate"),
            xsts: endpoint("https://xsts.auth.xboxlive.com/xsts/authorize"),
            minecraft_login: endpoint(
                "https://api.minecraftservices.com/authentication/login_with_xbox",
            ),
            minecraft_profile: endpoint("https://api.minecraftservices.com/minecraft/profile"),
        }
    }
}

#[derive(Debug)]
pub struct MicrosoftLoginOutcome {
    pub account: AccountRecord,
    pub tokens: LaunchAuthTokens,
    pub refresh_token: RedactedSecret,
    /// Minecraft access token expiry in Unix seconds.
    pub expires_at: i64,
    profile_id: Uuid,
}

impl MicrosoftLoginOutcome {
    /// Pass this to the encrypted credential adapter under `account.cred_key`.
    pub fn credentials(&self) -> AuthCredentials {
        AuthCredentials::Microsoft {
            profile_id: self.profile_id,
            username: self.tokens.username.clone(),
            access_token: RedactedSecret::new(self.tokens.access_token.clone()),
            refresh_token: self.refresh_token.clone(),
            expires_at: self.expires_at,
        }
    }
}

#[derive(Clone)]
pub struct MicrosoftAuthProvider {
    client: Arc<RwLock<Client>>,
    client_factory: Option<AuthClientBuilderFactory>,
    client_id: Option<String>,
    endpoints: Arc<MicrosoftEndpoints>,
    credentials: Arc<dyn AuthCredentialStore>,
    refresh_locks: KeyedRefreshLocks,
}

impl MicrosoftAuthProvider {
    /// An explicit client ID takes precedence over runtime and build-time `DMC_MS_CLIENT_ID`.
    /// Construction also works without an ID so offline launch remains available.
    pub fn new(
        client_id: Option<&str>,
        endpoints: MicrosoftEndpoints,
        http: ClientBuilder,
        credentials: Arc<dyn AuthCredentialStore>,
    ) -> DmcResult<Self> {
        Self::build_internal(client_id, endpoints, auth_client(http)?, None, credentials)
    }

    /// Initializes the provider with a reusable `ClientBuilder` factory (e.g. bound to user proxy & UA, A17).
    pub fn with_client_factory(
        client_id: Option<&str>,
        endpoints: MicrosoftEndpoints,
        factory: AuthClientBuilderFactory,
        credentials: Arc<dyn AuthCredentialStore>,
    ) -> DmcResult<Self> {
        let initial = auth_client(factory()?)?;
        Self::build_internal(client_id, endpoints, initial, Some(factory), credentials)
    }

    fn build_internal(
        client_id: Option<&str>,
        endpoints: MicrosoftEndpoints,
        client: Client,
        client_factory: Option<AuthClientBuilderFactory>,
        credentials: Arc<dyn AuthCredentialStore>,
    ) -> DmcResult<Self> {
        if [
            &endpoints.authorize,
            &endpoints.device_code,
            &endpoints.token,
            &endpoints.xbox_live,
            &endpoints.xsts,
            &endpoints.minecraft_login,
            &endpoints.minecraft_profile,
        ]
        .into_iter()
        .any(|url| !secure_endpoint(url) || url.query().is_some())
        {
            return Err(DmcError::invalid_params(
                "微软登录端点须使用 HTTPS 或本机回环地址。",
            ));
        }

        let configured = std::env::var("DMC_MS_CLIENT_ID").ok();
        let client_id = [
            client_id,
            configured.as_deref(),
            option_env!("DMC_MS_CLIENT_ID"),
        ]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|id| !id.is_empty())
        .map(str::to_owned);

        Ok(Self {
            client: Arc::new(RwLock::new(client)),
            client_factory,
            client_id,
            endpoints: Arc::new(endpoints),
            credentials,
            refresh_locks: KeyedRefreshLocks::default(),
        })
    }

    pub(super) fn http_client(&self) -> Client {
        self.client
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Hot-swaps the underlying HTTP client with updated proxy / User-Agent settings (A17).
    pub fn set_http_client(&self, http: ClientBuilder) -> DmcResult<()> {
        let next = auth_client(http)?;
        *self.client.write().unwrap_or_else(|e| e.into_inner()) = next;
        Ok(())
    }

    /// Rebuilds the underlying HTTP client from the configured `AuthClientBuilderFactory`, if any.
    pub fn reload_http_client(&self) -> DmcResult<()> {
        if let Some(factory) = &self.client_factory {
            self.set_http_client(factory()?)?;
        }
        Ok(())
    }

    fn client_id(&self) -> DmcResult<&str> {
        self.client_id.as_deref().ok_or_else(|| {
            DmcError::auth_failed("未配置微软登录 Client ID。")
                .with_hint("请在高级设置填写已获准使用 Minecraft API 的 Client ID，或设置 DMC_MS_CLIENT_ID 后重启。")
        })
    }

    /// Renew an account's Minecraft login without opening a browser.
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
            ));
        }
        let outcome = self.refresh(account, &refresh_token, cancel).await?;
        self.credentials.save(key, &outcome.credentials()).await?;
        Ok(outcome.tokens)
    }
}

fn launch_tokens(username: String, uuid: Uuid, access_token: String) -> LaunchAuthTokens {
    LaunchAuthTokens {
        username,
        uuid: uuid.simple().to_string(),
        access_token,
        user_type: "msa".to_owned(),
        extra_jvm_args: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::token_chain::xbox_error_message;
    use super::*;
    use crate::auth::tests::MockCredentials;
    use crate::error::ErrorCode;

    #[tokio::test]
    async fn missing_client_id_reports_configuration_guidance_before_network() {
        let mut provider = MicrosoftAuthProvider::new(
            None,
            MicrosoftEndpoints::default(),
            Client::builder().no_proxy(),
            Arc::new(MockCredentials::default()),
        )
        .unwrap();
        provider.client_id = None;
        let browser_error = provider.begin_browser_login().await.err().unwrap();
        let device_error = provider
            .begin_device_login(CancellationToken::new())
            .await
            .err()
            .unwrap();
        for error in [browser_error, device_error] {
            assert_eq!(error.code, ErrorCode::AuthFailed);
            assert!(error.message.contains("未配置微软登录 Client ID"));
            assert!(error.hint.unwrap().contains("DMC_MS_CLIENT_ID"));
        }
    }

    #[test]
    fn xbox_error_message_distinguishes_profile_family_and_region() {
        for (code, message) in [
            (2148916233, "尚未创建 Xbox 档案"),
            (2148916235, "地区不支持 Xbox 服务"),
            (2148916238, "加入微软家庭组"),
        ] {
            assert!(xbox_error_message(code).unwrap().contains(message));
        }
        assert!(xbox_error_message(1).is_none());
    }
}
