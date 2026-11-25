//! 微软正版双模式登录（本机回环 PKCE 浏览器授权 + 设备码轮询）与 Xbox/Minecraft 令牌链管理。
//!
//! 负责从微软 OAuth 2.0 授权一路换取 Xbox Live、XSTS 与 Minecraft Java 版访问令牌及正版角色档案：
//! - 严禁硬编码真实 `Client ID`（通过显式参数或环境变量 `DMC_MS_CLIENT_ID` 注入，未配时仅在发起微软登录时给出中文指引，`INV-01`/`INV-04`）；
//! - 启动前按账号 `cred_key` 加锁检查令牌剩余有效期（预留 30s 时钟偏移余量），过期时自动静默刷新并原子回写加密保险箱；
//! - 内部 `reqwest::Client` 置于 `RwLock` 之后，支持运行时无重启热应用最新的用户代理配置。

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

/// 微软浏览器授权会话。
pub use browser::MicrosoftBrowserLogin;
/// 微软设备描述与设备码授权会话。
pub use device_code::{MicrosoftDeviceCode, MicrosoftDeviceLogin};
use token_chain::OAuthError;

const SCOPE: &str = "XboxLive.signin offline_access";
/// 令牌到期前提前 30 秒触发静默刷新，防止卡在过期临界点启动游戏后进服立刻报会话无效。
const REFRESH_SKEW_SECONDS: i64 = 30;

/// 微软 OAuth、Xbox Live、XSTS 与 Minecraft 官方鉴权接口地址集合（默认正式环境，测试可指向本机回环模拟服）。
#[derive(Debug, Clone)]
pub struct MicrosoftEndpoints {
    /// 微软 OAuth 2.0 浏览器授权页地址。
    pub authorize: Url,
    /// 微软 OAuth 2.0 设备码申请接口地址。
    pub device_code: Url,
    /// 微软 OAuth 2.0 令牌换取与刷新接口地址。
    pub token: Url,
    /// Xbox Live 用户身份认证（RPS）接口地址。
    pub xbox_live: Url,
    /// Xbox 安全令牌服务（XSTS）授权接口地址。
    pub xsts: Url,
    /// 使用 Xbox 票据换取 Minecraft 访问令牌接口地址。
    pub minecraft_login: Url,
    /// 查询正版 Minecraft Java 版角色档案与皮肤接口地址。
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

/// 微软正版登录或静默刷新成功后的完整产物。
#[derive(Debug)]
pub struct MicrosoftLoginOutcome {
    /// 更新了角色名、UUID 与时间戳的账号记录（供写入 `config.toml`）。
    pub account: AccountRecord,
    /// 可直接用于启动游戏的鉴权参数。
    pub tokens: LaunchAuthTokens,
    /// 微软 OAuth 刷新令牌（受脱敏包装保护）。
    pub refresh_token: RedactedSecret,
    /// Minecraft 访问令牌过期的 Unix 秒级时间戳。
    pub expires_at: i64,
    profile_id: Uuid,
}

impl MicrosoftLoginOutcome {
    /// 组装需要以 `account.cred_key` 为键加密写入 `AuthCredentialStore` 的私密凭据包。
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

/// 微软正版账号鉴权提供者（支持 PKCE 浏览器登录、设备码登录、自动刷新与代理客户端热替换）。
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
    /// 使用单次 `ClientBuilder` 创建微软鉴权提供者。
    ///
    /// `client_id` 优先级为「显式传参 -> 运行时环境变量 `DMC_MS_CLIENT_ID` -> 编译期 `DMC_MS_CLIENT_ID`」；
    /// 即使未提供 `client_id` 也能成功构造，确保无微软配置时不影响启动器整体启动与离线游玩（`INV-01`）。
    pub fn new(
        client_id: Option<&str>,
        endpoints: MicrosoftEndpoints,
        http: ClientBuilder,
        credentials: Arc<dyn AuthCredentialStore>,
    ) -> DmcResult<Self> {
        Self::build_internal(client_id, endpoints, auth_client(http)?, None, credentials)
    }

    /// 使用绑定最新网络代理配置的 `AuthClientBuilderFactory` 创建微软鉴权提供者。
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

        let client_id = client_id
            .map(super::normalize_microsoft_client_id)
            .transpose()?;
        let configured = std::env::var("DMC_MS_CLIENT_ID").ok();
        let client_id = [
            client_id,
            configured.as_deref(),
            option_env!("DMC_MS_CLIENT_ID"),
        ]
        .into_iter()
        .flatten()
        .find_map(|id| super::normalize_microsoft_client_id(id).ok())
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

    /// 获取当前微软鉴权客户端快照。
    pub(super) fn http_client(&self) -> Client {
        self.client
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// 热替换底层 `reqwest::Client`（如用户在设置中修改了 HTTP/SOCKS5 代理或礼貌 `User-Agent` 后立即生效）。
    pub fn set_http_client(&self, http: ClientBuilder) -> DmcResult<()> {
        let next = auth_client(http)?;
        *self.client.write().unwrap_or_else(|e| e.into_inner()) = next;
        Ok(())
    }

    /// 若注入了客户端工厂，则按最新网络参数重新构造并热替换底层 HTTP 客户端。
    pub fn reload_http_client(&self) -> DmcResult<()> {
        if let Some(factory) = &self.client_factory {
            self.set_http_client(factory()?)?;
        }
        Ok(())
    }

    /// 返回该提供方用于登录与刷新令牌的公开 OAuth 客户端 ID。
    pub(crate) fn client_id(&self) -> DmcResult<&str> {
        self.client_id.as_deref().ok_or_else(|| {
            DmcError::auth_failed("未配置微软登录 Client ID。")
                .with_hint("请在高级设置填写已获准使用 Minecraft API 的 Client ID，或设置 DMC_MS_CLIENT_ID 后重启。")
        })
    }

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
