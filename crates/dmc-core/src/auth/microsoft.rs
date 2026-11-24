//! Microsoft OAuth, Xbox Live, and Minecraft profile authentication.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use reqwest::{Client, ClientBuilder, StatusCode};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::Mutex;
use tokio::time::{sleep, timeout_at, Instant};
use tokio_util::sync::CancellationToken;
use url::Url;
use uuid::Uuid;

use super::{
    account_uuid, auth_client, cancellable, credential_key, json, secure_endpoint, send,
    unexpected_status, AuthCredentialStore, AuthCredentials,
};
use crate::error::{DmcError, DmcResult};
use crate::traits::AuthProvider;
use crate::types::{AccountKind, AccountRecord, LaunchAuthTokens, RedactedSecret};

mod browser;
pub use browser::MicrosoftBrowserLogin;

const SCOPE: &str = "XboxLive.signin offline_access";
const DEVICE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";
const OAUTH_STAGE: &str = "微软授权换票";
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
    client: Client,
    client_id: Option<String>,
    endpoints: Arc<MicrosoftEndpoints>,
    credentials: Arc<dyn AuthCredentialStore>,
    refresh_lock: Arc<Mutex<()>>,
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
            client: auth_client(http)?,
            client_id,
            endpoints: Arc::new(endpoints),
            credentials,
            refresh_lock: Arc::default(),
        })
    }

    fn client_id(&self) -> DmcResult<&str> {
        self.client_id.as_deref().ok_or_else(|| {
            DmcError::auth_failed("未配置微软登录 Client ID。")
                .with_hint("请在高级设置填写已获准使用 Minecraft API 的 Client ID，或设置 DMC_MS_CLIENT_ID 后重启。")
        })
    }

    pub async fn begin_device_login(
        &self,
        cancel: CancellationToken,
    ) -> DmcResult<MicrosoftDeviceLogin> {
        cancellable(&cancel, async {
            let client_id = self.client_id()?;
            let started_at = Instant::now();
            let response = send(
                self.client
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
                .ok_or_else(device_expired)?;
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

    async fn exchange_oauth(&self, form: &[(&str, &str)]) -> Result<OAuthToken, OAuthError> {
        let response = self
            .client
            .post(self.endpoints.token.clone())
            .form(form)
            .send()
            .await
            .map_err(|error| {
                if error.is_timeout() {
                    OAuthError::Timeout
                } else {
                    OAuthError::Other(DmcError::network(
                        "微软授权换票请求失败，请检查网络后重试。",
                    ))
                }
            })?;

        if !response.status().is_success() {
            return Err(oauth_error(response, OAUTH_STAGE).await);
        }
        response.json().await.map_err(|error| {
            if error.is_timeout() {
                OAuthError::Timeout
            } else {
                OAuthError::Other(DmcError::auth_failed("微软授权换票返回的数据格式有误。"))
            }
        })
    }

    async fn minecraft_login(
        &self,
        oauth: OAuthToken,
        existing: Option<(&AccountRecord, &RedactedSecret)>,
    ) -> DmcResult<MicrosoftLoginOutcome> {
        if oauth.access_token.is_empty() {
            return Err(DmcError::auth_failed("微软未返回访问令牌，请重新登录。"));
        }
        let refresh_token = oauth
            .refresh_token
            .filter(|token| !token.is_empty())
            .map(RedactedSecret::new)
            .or_else(|| existing.map(|(_, token)| token.clone()))
            .ok_or_else(|| {
                DmcError::auth_failed("微软未返回刷新令牌，请重新登录并允许离线访问。")
            })?;

        let ticket = self.xbox_ticket(&oauth.access_token).await?;
        let started_at = Utc::now().timestamp();
        let response = send(
            self.client
                .post(self.endpoints.minecraft_login.clone())
                .json(&json!({ "identityToken": ticket.expose_secret() })),
            "Minecraft 登录",
        )
        .await?;
        if !response.status().is_success() {
            return Err(unexpected_status("Minecraft 登录", response.status()));
        }
        let minecraft: MinecraftToken = json(response, "Minecraft 登录").await?;
        let expires_at = started_at
            .checked_add(minecraft.expires_in)
            .filter(|expires_at| *expires_at > Utc::now().timestamp())
            .ok_or_else(|| DmcError::auth_failed("Minecraft 返回的登录有效期有误。"))?;
        if minecraft.access_token.is_empty() {
            return Err(DmcError::auth_failed("Minecraft 未返回访问令牌。"));
        }

        let profile = self.minecraft_profile(&minecraft.access_token).await?;
        if profile.name.trim().is_empty() || profile.name.chars().any(char::is_control) {
            return Err(DmcError::auth_failed("Minecraft 返回的角色名有误。"));
        }
        let uuid = account_uuid(&profile.id)?;
        let mut account = if let Some((account, _)) = existing {
            if account_uuid(&account.uuid)? != uuid {
                return Err(DmcError::auth_failed(
                    "微软账号返回了不同的 Minecraft 角色，请重新登录。",
                ));
            }
            account.clone()
        } else {
            let id = Uuid::new_v4().to_string();
            AccountRecord {
                cred_key: Some(format!("auth:{id}")),
                id,
                kind: self.kind(),
                username: String::new(),
                uuid: String::new(),
                yggdrasil_api_url: None,
                skin_url: None,
                updated_at: String::new(),
            }
        };
        account.username = profile.name;
        account.uuid = uuid.simple().to_string();
        account.updated_at = Utc::now().to_rfc3339();
        let tokens = launch_tokens(account.username.clone(), uuid, minecraft.access_token);

        Ok(MicrosoftLoginOutcome {
            account,
            tokens,
            refresh_token,
            expires_at,
            profile_id: uuid,
        })
    }

    async fn xbox_ticket(&self, oauth_token: &str) -> DmcResult<RedactedSecret> {
        let response = send(
            self.client
                .post(self.endpoints.xbox_live.clone())
                .header("x-xbl-contract-version", "1")
                .json(&json!({
                    "Properties": {
                        "AuthMethod": "RPS",
                        "SiteName": "user.auth.xboxlive.com",
                        "RpsTicket": format!("d={oauth_token}"),
                    },
                    "RelyingParty": "http://auth.xboxlive.com",
                    "TokenType": "JWT",
                })),
            "Xbox Live 登录",
        )
        .await?;
        if !response.status().is_success() {
            return Err(xbox_error(response, "Xbox Live 登录").await);
        }
        let xbl: XboxUserToken = json(response, "Xbox Live 登录").await?;
        if xbl.token.is_empty() {
            return Err(DmcError::auth_failed("Xbox Live 未返回登录令牌。"));
        }

        let response = send(
            self.client
                .post(self.endpoints.xsts.clone())
                .header("x-xbl-contract-version", "1")
                .json(&json!({
                    "Properties": { "SandboxId": "RETAIL", "UserTokens": [xbl.token] },
                    "RelyingParty": "rp://api.minecraftservices.com/",
                    "TokenType": "JWT",
                })),
            "Xbox 安全授权",
        )
        .await?;
        if !response.status().is_success() {
            return Err(xbox_error(response, "Xbox 安全授权").await);
        }
        let xsts: XstsToken = json(response, "Xbox 安全授权").await?;
        let [claim] = xsts.display_claims.xui.as_slice() else {
            return Err(DmcError::auth_failed("Xbox 安全授权未返回有效的用户标识。"));
        };
        if claim.uhs.is_empty() || xsts.token.is_empty() {
            return Err(DmcError::auth_failed("Xbox 安全授权返回的令牌不完整。"));
        }

        Ok(RedactedSecret::new(format!(
            "XBL3.0 x={};{}",
            claim.uhs, xsts.token
        )))
    }

    async fn minecraft_profile(&self, token: &str) -> DmcResult<MinecraftProfile> {
        let response = send(
            self.client
                .get(self.endpoints.minecraft_profile.clone())
                .bearer_auth(token),
            "Minecraft Java 版角色查询",
        )
        .await?;
        match response.status() {
            StatusCode::OK => json(response, "Minecraft Java 版角色查询").await,
            StatusCode::NOT_FOUND => Err(DmcError::auth_failed(
                "该账号未购买 Minecraft Java 版，或尚未创建 Java 版角色。",
            )
            .with_hint(
                "请确认该账号已购买 Java 版或拥有有效订阅，并在官方启动器中创建角色后重试。",
            )),
            status => Err(unexpected_status("Minecraft Java 版角色查询", status)),
        }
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
                let guard = self.refresh_lock.lock().await;
                let Some(AuthCredentials::Microsoft {
                    profile_id,
                    username,
                    access_token,
                    refresh_token,
                    expires_at,
                }) = self.credentials.load(key).await?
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
        // Commit the replacement pair together, even if launch is cancelled after exchange.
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

impl MicrosoftDeviceLogin {
    pub fn code(&self) -> &MicrosoftDeviceCode {
        &self.display
    }

    /// Poll asynchronously after displaying the device code. The session is consumed.
    pub async fn complete(self, cancel: CancellationToken) -> DmcResult<MicrosoftLoginOutcome> {
        let oauth = cancellable(&cancel, async {
            timeout_at(self.deadline, self.poll())
                .await
                .map_err(|_| device_expired())?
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
                return Err(device_expired());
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

fn device_expired() -> DmcError {
    DmcError::auth_failed("微软设备码已过期，请重新获取设备码。")
}

enum OAuthError {
    Pending,
    SlowDown,
    Expired,
    Timeout,
    Other(DmcError),
}

impl OAuthError {
    fn into_error(self) -> DmcError {
        match self {
            Self::Pending => DmcError::auth_failed("微软授权尚未完成。"),
            Self::SlowDown => DmcError::network("微软授权请求过于频繁，请稍后重试。"),
            Self::Expired => device_expired(),
            Self::Timeout => DmcError::network("微软授权换票超时，请检查网络后重试。"),
            Self::Other(error) => error,
        }
    }
}

async fn oauth_error(response: reqwest::Response, stage: &str) -> OAuthError {
    let status = response.status();
    let body = response.json::<OAuthErrorResponse>().await.ok();
    let error = body.as_ref().map(|body| body.error.as_str());
    match error {
        Some("authorization_pending") => OAuthError::Pending,
        Some("slow_down") => OAuthError::SlowDown,
        Some("expired_token") => OAuthError::Expired,
        Some("authorization_declined" | "access_denied") => {
            OAuthError::Other(DmcError::auth_failed("微软登录授权被拒绝，请重新登录。"))
        }
        Some("invalid_grant") => {
            OAuthError::Other(DmcError::auth_failed("微软登录授权已失效，请重新登录。"))
        }
        Some("invalid_client" | "unauthorized_client" | "invalid_scope") => OAuthError::Other(
            DmcError::auth_failed("微软应用配置不正确或尚未获准访问所需服务。")
                .with_hint("请检查 Client ID、公共客户端设置和 Minecraft API 权限。"),
        ),
        _ => OAuthError::Other(unexpected_status(stage, status)),
    }
}

async fn xbox_error(response: reqwest::Response, stage: &str) -> DmcError {
    let status = response.status();
    let body = response.json::<XboxErrorResponse>().await.ok();
    body.and_then(|body| body.xerr)
        .and_then(xbox_error_message)
        .map_or_else(|| unexpected_status(stage, status), DmcError::auth_failed)
}

fn xbox_error_message(xerr: u64) -> Option<&'static str> {
    match xerr {
        2148916233 => Some("该微软账号尚未创建 Xbox 档案，请先登录 Xbox 网站创建档案后重试。"),
        2148916235 => Some("该账号所在的国家或地区不支持 Xbox 服务，请检查微软账号的地区设置。"),
        2148916236 | 2148916237 => {
            Some("该账号需要先完成 Xbox 要求的年龄验证，请登录 Xbox 网站处理。")
        }
        2148916238 => {
            Some("该账号是未成年人账号，请让家长将它加入微软家庭组并允许 Xbox 在线游戏。")
        }
        _ => None,
    }
}

#[derive(Deserialize)]
struct OAuthErrorResponse {
    error: String,
}

#[derive(Deserialize)]
struct OAuthToken {
    access_token: String,
    refresh_token: Option<String>,
}

#[derive(Deserialize)]
struct DeviceCodeResponse {
    device_code: String,
    user_code: String,
    verification_uri: Url,
    expires_in: u64,
    interval: Option<u64>,
}

#[derive(Deserialize)]
struct XboxUserToken {
    #[serde(rename = "Token")]
    token: String,
}

#[derive(Deserialize)]
struct XboxErrorResponse {
    #[serde(rename = "XErr")]
    xerr: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct XstsToken {
    token: String,
    display_claims: XboxClaims,
}

#[derive(Deserialize)]
struct XboxClaims {
    xui: Vec<XboxUserClaim>,
}

#[derive(Deserialize)]
struct XboxUserClaim {
    uhs: String,
}

#[derive(Deserialize)]
struct MinecraftToken {
    access_token: String,
    expires_in: i64,
}

#[derive(Deserialize)]
struct MinecraftProfile {
    id: String,
    name: String,
}

#[cfg(test)]
mod tests {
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
