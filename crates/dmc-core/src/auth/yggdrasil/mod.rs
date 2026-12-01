//! Yggdrasil 外置皮肤站鉴权提供者（`YggdrasilAuthProvider`）。
//!
//! 对接 LittleSkin、Blessing Skin、Ely.by 等兼容 `authlib-injector` 规范的第三方皮肤站：
//! - **严格 `204` 验活**：`/authserver/validate` 仅将 HTTP `204 No Content` 视为有效令牌，防止校园网认证页返 `200 OK` 被误判通过；
//! - **并发不串锁**：按规范化 `cred_key` 分桶加锁，锁内通过 `tokio::try_join!` 并行拉取服务器元数据与校验令牌状态；
//! - **连接约束**：公网连接使用同一个受限 DNS 解析器，显式本地地址使用可热重载的网络配置。

use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use reqwest::{Client, ClientBuilder, Response, StatusCode};
use serde::Deserialize;
use serde_json::json;
use tokio_util::sync::CancellationToken;
use url::Url;
use uuid::Uuid;

use super::{
    account_uuid, auth_client, cancellable, credential_key, json_bounded, load_credentials_compat,
    send, unexpected_status, AuthClientBuilderFactory, AuthCredentialStore, AuthCredentials,
    KeyedRefreshLocks, MAX_AUTH_JSON_BYTES,
};
use crate::error::{DmcError, DmcResult};
use crate::traits::AuthProvider;
use crate::types::{AccountKind, AccountRecord, LaunchAuthTokens, RedactedSecret};

mod endpoints;
mod injector;
mod login;
mod presets;

use endpoints::guarded_public_client;
use injector::metadata;
/// 外置皮肤站元数据与注入器参数配置。
pub use injector::{
    ServerDisplayMetadata, YggdrasilServer, MAX_METADATA_BYTES, MAX_PREFETCHED_ARG_BYTES,
};
/// 外置登录会话、角色及登录结果。
pub use login::{YggdrasilLogin, YggdrasilLoginOutcome, YggdrasilProfile};
use presets::parse_endpoint;
/// 皮肤站预设与拖拽链接解析。
pub use presets::{parse_yggdrasil_url, YggdrasilPreset, YGGDRASIL_PRESETS};

/// 外置皮肤站（Yggdrasil / `authlib-injector`）鉴权提供者。
#[derive(Clone)]
pub struct YggdrasilAuthProvider {
    client: Arc<RwLock<Client>>,
    public_client: Client,
    client_factory: Option<AuthClientBuilderFactory>,
    credentials: Arc<dyn AuthCredentialStore>,
    authlib_injector_jar: PathBuf,
    refresh_locks: KeyedRefreshLocks,
}

impl YggdrasilAuthProvider {
    /// 使用单次 `ClientBuilder` 与公共池中已校验的 `authlib-injector.jar` 路径创建提供者。
    pub fn new(
        http: ClientBuilder,
        credentials: Arc<dyn AuthCredentialStore>,
        authlib_injector_jar: PathBuf,
    ) -> DmcResult<Self> {
        Ok(Self {
            client: Arc::new(RwLock::new(auth_client(http)?)),
            client_factory: None,
            public_client: guarded_public_client()?,
            credentials,
            authlib_injector_jar,
            refresh_locks: KeyedRefreshLocks::default(),
        })
    }

    /// 使用绑定最新用户代理配置的 `AuthClientBuilderFactory` 创建外置鉴权提供者。
    pub fn with_client_factory(
        factory: AuthClientBuilderFactory,
        credentials: Arc<dyn AuthCredentialStore>,
        authlib_injector_jar: PathBuf,
    ) -> DmcResult<Self> {
        let initial = auth_client(factory()?)?;
        Ok(Self {
            client: Arc::new(RwLock::new(initial)),
            client_factory: Some(factory),
            public_client: guarded_public_client()?,
            credentials,
            authlib_injector_jar,
            refresh_locks: KeyedRefreshLocks::default(),
        })
    }

    fn http_client(&self) -> Client {
        self.client
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// 热替换显式本地地址使用的客户端，使最新代理与礼貌 `User-Agent` 生效。
    pub fn set_http_client(&self, http: ClientBuilder) -> DmcResult<()> {
        let next = auth_client(http)?;
        *self.client.write().unwrap_or_else(|e| e.into_inner()) = next;
        Ok(())
    }

    /// 若注入了客户端工厂，则按最新网络参数重建并热替换底层 HTTP 客户端。
    pub fn reload_http_client(&self) -> DmcResult<()> {
        if let Some(factory) = &self.client_factory {
            self.set_http_client(factory()?)?;
        }
        Ok(())
    }

    async fn validate(
        &self,
        api_url: &Url,
        access_token: &RedactedSecret,
        client_token: &RedactedSecret,
    ) -> DmcResult<bool> {
        let response = send(
            self.endpoint_client(api_url, api_url)?
                .post(auth_url(api_url, "validate"))
                .json(&json!({
                    "accessToken": access_token.expose_secret(),
                    "clientToken": client_token.expose_secret(),
                })),
            "外置登录令牌校验",
        )
        .await?;
        // Yggdrasil 规范定义 `/authserver/validate` 有效令牌只返 HTTP 204；若返 200（如劫持页）必须按异常处理。
        match response.status() {
            StatusCode::NO_CONTENT => Ok(true),
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Ok(false),
            status => Err(unexpected_status("外置登录令牌校验", status)),
        }
    }

    async fn refresh(
        &self,
        api_url: &Url,
        access_token: &RedactedSecret,
        client_token: &RedactedSecret,
        select_profile: Option<&YggdrasilProfile>,
    ) -> DmcResult<TokenResponse> {
        let mut payload = json!({
            "accessToken": access_token.expose_secret(),
            "clientToken": client_token.expose_secret(),
        });
        if let Some(profile) = select_profile {
            payload["selectedProfile"] = json!(profile);
        }
        let response = send(
            self.endpoint_client(api_url, api_url)?
                .post(auth_url(api_url, "refresh"))
                .json(&payload),
            "外置登录令牌刷新",
        )
        .await?;
        token_response(response, client_token, "外置登录令牌刷新").await
    }
}

#[async_trait]
impl AuthProvider for YggdrasilAuthProvider {
    fn kind(&self) -> AccountKind {
        AccountKind::Yggdrasil
    }

    async fn refresh_or_prepare_launch(
        &self,
        account: &AccountRecord,
        cancel: CancellationToken,
    ) -> DmcResult<LaunchAuthTokens> {
        let key = credential_key(account, self.kind())?;
        let api_url = parse_endpoint(
            account
                .yggdrasil_api_url
                .as_deref()
                .ok_or_else(|| DmcError::auth_failed("外置账号缺少服务器地址，请重新登录。"))?,
        )?;
        let uuid = account_uuid(&account.uuid)?;
        let (_guard, server, access_token, client_token, username, is_valid) =
            cancellable(&cancel, async {
                let guard = self.refresh_locks.lock(key).await;
                let Some(AuthCredentials::Yggdrasil {
                    api_url: saved_url,
                    profile_id,
                    username,
                    access_token,
                    client_token,
                }) = load_credentials_compat(self.credentials.as_ref(), account, key).await?
                else {
                    return Err(DmcError::auth_failed("找不到外置登录凭据，请重新登录。"));
                };
                if api_url != saved_url {
                    return Err(DmcError::auth_failed(
                        "外置登录服务器地址已更改，请重新登录。",
                    ));
                }
                if uuid != profile_id || !valid_profile_name(&username) {
                    return Err(DmcError::auth_failed(
                        "外置登录凭据与角色不匹配，请重新登录。",
                    ));
                }
                let (server, is_valid) = tokio::try_join!(
                    async {
                        metadata(
                            api_url.origin(),
                            api_url.clone(),
                            self.metadata_request(&api_url, &api_url).await?,
                        )
                        .await
                    },
                    self.validate(&api_url, &access_token, &client_token),
                )?;
                Ok((
                    guard,
                    server,
                    access_token,
                    client_token,
                    username,
                    is_valid,
                ))
            })
            .await?;

        let args = server.jvm_args(&self.authlib_injector_jar)?;
        let (username, access_token) = if is_valid {
            (username, access_token)
        } else {
            if cancel.is_cancelled() {
                return Err(DmcError::cancelled("登录已取消。"));
            }
            let result = self
                .refresh(&api_url, &access_token, &client_token, None)
                .await?;
            let username = match result.selected_profile {
                Some(profile) if profile.id == uuid => profile.name,
                Some(_) => {
                    return Err(DmcError::auth_failed(
                        "外置登录返回了不同的角色，请重新登录。",
                    ))
                }
                None => username,
            };
            let access_token = RedactedSecret::new(result.access_token);
            self.credentials
                .save(
                    key,
                    &AuthCredentials::Yggdrasil {
                        api_url,
                        profile_id: uuid,
                        username: username.clone(),
                        access_token: access_token.clone(),
                        client_token,
                    },
                )
                .await?;
            (username, access_token)
        };
        Ok(launch_tokens(username, uuid, &access_token, args))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TokenResponse {
    access_token: String,
    client_token: String,
    selected_profile: Option<YggdrasilProfile>,
    #[serde(default)]
    available_profiles: Vec<YggdrasilProfile>,
}

async fn token_response(
    response: Response,
    client_token: &RedactedSecret,
    stage: &str,
) -> DmcResult<TokenResponse> {
    match response.status() {
        StatusCode::BAD_REQUEST | StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
            return Err(DmcError::auth_failed(format!(
                "{stage}被拒绝，请检查账号、密码，或重新登录。"
            )));
        }
        status if !status.is_success() => return Err(unexpected_status(stage, status)),
        _ => {}
    }
    let result: TokenResponse = json_bounded(response, MAX_AUTH_JSON_BYTES, stage).await?;
    if result.access_token.is_empty() || result.client_token != client_token.expose_secret() {
        return Err(DmcError::auth_failed(format!("{stage}返回了无效的令牌。")));
    }
    if result
        .selected_profile
        .iter()
        .chain(&result.available_profiles)
        .any(|profile| !valid_profile_name(&profile.name))
    {
        return Err(DmcError::auth_failed(format!(
            "{stage}返回了无效的角色名。"
        )));
    }
    Ok(result)
}

fn valid_profile_name(name: &str) -> bool {
    !name.trim().is_empty() && !name.chars().any(char::is_control)
}

fn auth_url(api_url: &Url, route: &str) -> Url {
    let mut url = api_url.clone();
    url.path_segments_mut()
        .expect("validated HTTP(S) API URL")
        .pop_if_empty()
        .extend(["authserver", route]);
    url
}

fn launch_tokens(
    username: String,
    uuid: Uuid,
    access_token: &RedactedSecret,
    extra_jvm_args: Vec<String>,
) -> LaunchAuthTokens {
    LaunchAuthTokens {
        username,
        uuid: uuid.simple().to_string(),
        access_token: access_token.expose_secret().to_owned(),
        user_type: "mojang".to_owned(),
        xuid: None,
        client_id: None,
        extra_jvm_args,
    }
}
