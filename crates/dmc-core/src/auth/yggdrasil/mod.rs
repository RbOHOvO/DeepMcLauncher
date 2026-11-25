//! Yggdrasil provider configuration, token validation and refresh for launch.

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use reqwest::{Client, ClientBuilder, Response, StatusCode};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;
use url::Url;
use uuid::Uuid;

use super::{
    account_uuid, auth_client, cancellable, credential_key, json, send, unexpected_status,
    AuthCredentialStore, AuthCredentials,
};
use crate::error::{DmcError, DmcResult};
use crate::traits::AuthProvider;
use crate::types::{AccountKind, AccountRecord, LaunchAuthTokens, RedactedSecret};

mod injector;
mod login;
mod presets;

use injector::metadata;
pub use injector::YggdrasilServer;
pub use login::{YggdrasilLogin, YggdrasilLoginOutcome, YggdrasilProfile};
use presets::parse_endpoint;
pub use presets::{parse_yggdrasil_url, YggdrasilPreset, YGGDRASIL_PRESETS};

#[derive(Clone)]
pub struct YggdrasilAuthProvider {
    client: Client,
    credentials: Arc<dyn AuthCredentialStore>,
    authlib_injector_jar: PathBuf,
    refresh_lock: Arc<Mutex<()>>,
}

impl YggdrasilAuthProvider {
    /// The launcher supplies the path to its verified authlib-injector JAR.
    pub fn new(
        http: ClientBuilder,
        credentials: Arc<dyn AuthCredentialStore>,
        authlib_injector_jar: PathBuf,
    ) -> DmcResult<Self> {
        Ok(Self {
            client: auth_client(http)?,
            credentials,
            authlib_injector_jar,
            refresh_lock: Arc::default(),
        })
    }

    async fn validate(
        &self,
        api_url: &Url,
        access_token: &RedactedSecret,
        client_token: &RedactedSecret,
    ) -> DmcResult<bool> {
        let response = send(
            self.client
                .post(auth_url(api_url, "validate"))
                .json(&json!({
                    "accessToken": access_token.expose_secret(),
                    "clientToken": client_token.expose_secret(),
                })),
            "外置登录令牌校验",
        )
        .await?;
        match response.status() {
            status if status.is_success() => Ok(true),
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
            self.client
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
                let guard = self.refresh_lock.lock().await;
                let Some(AuthCredentials::Yggdrasil {
                    api_url: saved_url,
                    profile_id,
                    username,
                    access_token,
                    client_token,
                }) = self.credentials.load(key).await?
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
                        metadata(api_url.clone(), self.metadata_request(&api_url).await?).await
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
            // A refresh may invalidate the old token. Finish saving the replacement if it succeeds.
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
    let result: TokenResponse = json(response, stage).await?;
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
        extra_jvm_args,
    }
}
