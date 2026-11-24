//! External Yggdrasil authentication and authlib-injector launch arguments.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use base64::{engine::general_purpose::STANDARD, Engine};
use chrono::Utc;
use reqwest::{header::LOCATION, Client, ClientBuilder, Response, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::Mutex;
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

const LINK_PREFIX: &str = "authlib-injector:yggdrasil-server:";
const ALI_HEADER: &str = "x-authlib-injector-api-location";
const MAX_DISCOVERY_HOPS: usize = 5;
const MAX_METADATA_BYTES: usize = 64 * 1024;

pub const YGGDRASIL_PRESETS: &[YggdrasilPreset] = &[
    YggdrasilPreset {
        name: "LittleSkin",
        api_url: "https://littleskin.cn/api/yggdrasil",
    },
    YggdrasilPreset {
        name: "Blessing Skin",
        api_url: "https://skin.prinzeugen.net/api/yggdrasil",
    },
    YggdrasilPreset {
        name: "Ely.by",
        api_url: "https://account.ely.by/api/authlib-injector",
    },
];

#[derive(Debug, Clone, Copy)]
pub struct YggdrasilPreset {
    pub name: &'static str,
    pub api_url: &'static str,
}

#[derive(Clone)]
pub struct YggdrasilServer {
    api_url: Url,
    prefetched: String,
}

impl YggdrasilServer {
    pub fn api_url(&self) -> &Url {
        &self.api_url
    }

    pub fn authlib_injector_prefetched(&self) -> &str {
        &self.prefetched
    }

    /// Returns individual process arguments, including any spaces in the JAR path.
    pub fn jvm_args(&self, jar: &Path) -> DmcResult<Vec<String>> {
        let jar = jar
            .to_str()
            .filter(|path| {
                !path.is_empty() && !path.contains('=') && !path.chars().any(char::is_control)
            })
            .ok_or_else(|| DmcError::auth_failed("authlib-injector JAR 路径无效。"))?;
        Ok(vec![
            format!("-javaagent:{jar}={}", self.api_url),
            format!("-Dauthlibinjector.yggdrasil.prefetched={}", self.prefetched),
        ])
    }
}

/// Parse a drag/paste link or an explicit Yggdrasil API URL. Decode the link once, preserving '+'.
pub fn parse_yggdrasil_url(input: &str) -> DmcResult<Url> {
    let input = input.trim();
    let Some(encoded) = input.strip_prefix(LINK_PREFIX) else {
        return parse_endpoint(input);
    };
    let mut bytes = Vec::with_capacity(encoded.len());
    let mut input = encoded.as_bytes().iter().copied();
    while let Some(byte) = input.next() {
        if byte == b'%' {
            let hex_digit = |byte: u8| char::from(byte).to_digit(16).map(|value| value as u8);
            let high = input.next().and_then(hex_digit).ok_or_else(invalid_url)?;
            let low = input.next().and_then(hex_digit).ok_or_else(invalid_url)?;
            bytes.push((high << 4) | low);
        } else {
            bytes.push(byte);
        }
    }
    parse_endpoint(std::str::from_utf8(&bytes).map_err(|_| invalid_url())?)
}

fn parse_endpoint(input: &str) -> DmcResult<Url> {
    let url = Url::parse(input).map_err(|_| invalid_url())?;
    check_endpoint(&url)?;
    Ok(url)
}

fn check_endpoint(url: &Url) -> DmcResult<()> {
    if secure_endpoint(url) && url.query().is_none() {
        Ok(())
    } else {
        Err(invalid_url())
    }
}

fn invalid_url() -> DmcError {
    DmcError::auth_failed(
        "外置登录地址无效，请填写 HTTPS API 地址或粘贴有效的 authlib-injector 链接。",
    )
}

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

    pub async fn discover(
        &self,
        input: &str,
        cancel: CancellationToken,
    ) -> DmcResult<YggdrasilServer> {
        cancellable(&cancel, async {
            let mut api_url = parse_yggdrasil_url(input)?;
            for _ in 0..=MAX_DISCOVERY_HOPS {
                let response = self.metadata_request(&api_url).await?;
                let header = if response.status().is_redirection() {
                    response.headers().get(LOCATION)
                } else {
                    response.headers().get(ALI_HEADER)
                };
                if let Some(location) = header {
                    let next = api_url
                        .join(location.to_str().map_err(|_| invalid_url())?)
                        .map_err(|_| invalid_url())?;
                    check_endpoint(&next)?;
                    if next != api_url {
                        api_url = next;
                        continue;
                    }
                }
                return metadata(api_url, response).await;
            }
            Err(DmcError::auth_failed(
                "外置登录 API 地址跳转次数过多，请直接填写 API 地址。",
            ))
        })
        .await
    }

    /// Authenticate and return the selectable roles. The password is only used for this request.
    pub async fn begin_login(
        &self,
        server: &YggdrasilServer,
        username: &str,
        password: &RedactedSecret,
        cancel: CancellationToken,
    ) -> DmcResult<YggdrasilLogin> {
        cancellable(&cancel, async {
            if username.trim().is_empty() || password.expose_secret().is_empty() {
                return Err(DmcError::auth_failed("请输入外置登录账号和密码。"));
            }
            let client_token = RedactedSecret::new(Uuid::new_v4().simple().to_string());
            let response = send(
                self.client
                    .post(auth_url(&server.api_url, "authenticate"))
                    .json(&json!({
                        "agent": { "name": "Minecraft", "version": 1 },
                        "username": username,
                        "password": password.expose_secret(),
                        "clientToken": client_token.expose_secret(),
                    })),
                "外置账号登录",
            )
            .await?;
            let result = token_response(response, &client_token, "外置账号登录").await?;
            let mut profiles = result.available_profiles;
            if let Some(profile) = result
                .selected_profile
                .as_ref()
                .filter(|profile| !profiles.iter().any(|candidate| candidate.id == profile.id))
            {
                profiles.push(profile.clone());
            }

            Ok(YggdrasilLogin {
                provider: self.clone(),
                server: server.clone(),
                access_token: RedactedSecret::new(result.access_token),
                client_token,
                selected_profile: result.selected_profile,
                profiles,
            })
        })
        .await
    }

    /// Sign in and use the server-selected or sole role. Call `begin_login` to present multiple roles.
    pub async fn login(
        &self,
        server: &YggdrasilServer,
        username: &str,
        password: &RedactedSecret,
        cancel: CancellationToken,
    ) -> DmcResult<YggdrasilLoginOutcome> {
        self.begin_login(server, username, password, cancel.clone())
            .await?
            .complete(None, cancel)
            .await
    }

    async fn metadata_request(&self, api_url: &Url) -> DmcResult<Response> {
        send(self.client.get(api_url.clone()), "外置登录元数据查询").await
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

pub struct YggdrasilLogin {
    provider: YggdrasilAuthProvider,
    server: YggdrasilServer,
    access_token: RedactedSecret,
    client_token: RedactedSecret,
    selected_profile: Option<YggdrasilProfile>,
    profiles: Vec<YggdrasilProfile>,
}

impl YggdrasilLogin {
    pub fn profiles(&self) -> &[YggdrasilProfile] {
        &self.profiles
    }

    /// Bind the selected role when the server returned an unbound token.
    pub async fn complete(
        self,
        profile_id: Option<Uuid>,
        cancel: CancellationToken,
    ) -> DmcResult<YggdrasilLoginOutcome> {
        cancellable(&cancel, async {
            let (profile, access_token) = if let Some(selected) = self.selected_profile {
                if profile_id.is_some_and(|id| selected.id != id) {
                    return Err(DmcError::auth_failed(
                        "服务器已将登录绑定到其他角色，请用所选角色重新登录。",
                    ));
                }
                (selected, self.access_token)
            } else {
                let profile = match (profile_id, self.profiles.as_slice()) {
                    (_, []) => Err(DmcError::auth_failed(
                        "该外置账号没有角色，请先前往皮肤站创建角色。",
                    )),
                    (Some(id), profiles) => profiles
                        .iter()
                        .find(|profile| profile.id == id)
                        .ok_or_else(|| DmcError::auth_failed("找不到所选的外置登录角色。")),
                    (None, [profile]) => Ok(profile),
                    (None, _) => Err(DmcError::auth_failed(
                        "此外置账号有多个角色，请选择要登录的角色。",
                    )),
                }?;
                let refreshed = self
                    .provider
                    .refresh(
                        &self.server.api_url,
                        &self.access_token,
                        &self.client_token,
                        Some(profile),
                    )
                    .await?;
                let bound = refreshed
                    .selected_profile
                    .filter(|bound| bound.id == profile.id)
                    .ok_or_else(|| DmcError::auth_failed("外置登录服务器未绑定所选角色。"))?;
                (bound, RedactedSecret::new(refreshed.access_token))
            };

            let id = Uuid::new_v4().to_string();
            let account = AccountRecord {
                cred_key: Some(format!("auth:{id}")),
                id,
                kind: AccountKind::Yggdrasil,
                username: profile.name,
                uuid: profile.id.simple().to_string(),
                yggdrasil_api_url: Some(self.server.api_url.to_string()),
                skin_url: None,
                updated_at: Utc::now().to_rfc3339(),
            };
            let args = self.server.jvm_args(&self.provider.authlib_injector_jar)?;
            let tokens = launch_tokens(account.username.clone(), profile.id, &access_token, args);
            let credentials = AuthCredentials::Yggdrasil {
                api_url: self.server.api_url,
                profile_id: profile.id,
                username: account.username.clone(),
                access_token,
                client_token: self.client_token,
            };
            Ok(YggdrasilLoginOutcome {
                account,
                tokens,
                credentials,
            })
        })
        .await
    }
}

#[derive(Debug)]
pub struct YggdrasilLoginOutcome {
    pub account: AccountRecord,
    pub tokens: LaunchAuthTokens,
    /// Pass this to the encrypted credential adapter under `account.cred_key`.
    pub credentials: AuthCredentials,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct YggdrasilProfile {
    #[serde(with = "uuid::serde::simple")]
    pub id: Uuid,
    pub name: String,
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

async fn metadata(api_url: Url, mut response: Response) -> DmcResult<YggdrasilServer> {
    if !response.status().is_success() {
        return Err(unexpected_status("外置登录元数据查询", response.status()));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| DmcError::network("读取外置登录元数据失败，请检查网络。"))?
    {
        if bytes.len() + chunk.len() > MAX_METADATA_BYTES {
            return Err(DmcError::auth_failed("外置登录服务器返回的元数据过大。"));
        }
        bytes.extend_from_slice(&chunk);
    }
    if !serde_json::from_slice::<serde_json::Value>(&bytes).is_ok_and(|value| value.is_object()) {
        return Err(DmcError::auth_failed(
            "外置登录服务器未返回有效的元数据，请检查 API 地址。",
        ));
    }
    Ok(YggdrasilServer {
        api_url,
        prefetched: STANDARD.encode(bytes),
    })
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
