//! 微软正版四步换票链路（OAuth 令牌 -> Xbox Live RPS -> XSTS 安全票据 -> Minecraft 令牌与正版角色校验）。
//!
//! 将底层协议状态码翻译为玩家一看就懂的中文排错提示（如区分「未创建 Xbox 档案」「未成年家庭组限制」「未购买 Java 版」），
//! 并在静默续期时强校验远端返回的 UUID 与本地保存角色一致，防止串号覆盖其他账号记录。

use chrono::Utc;
use reqwest::StatusCode;
use serde::Deserialize;
use serde_json::json;
use url::Url;
use uuid::Uuid;

use super::refresh::launch_tokens;
use super::token_errors::{minecraft_login_error, oauth_error, xbox_error, OAuthError};
use super::{MicrosoftAuthProvider, MicrosoftLoginOutcome};
use crate::auth::{account_uuid, json, send, unexpected_status};
use crate::error::{DmcError, DmcResult};
use crate::traits::AuthProvider;
use crate::types::{AccountRecord, RedactedSecret};

const OAUTH_STAGE: &str = "微软授权换票";

impl MicrosoftAuthProvider {
    /// 提交 OAuth 表单并返回微软令牌。
    pub(super) async fn exchange_oauth(
        &self,
        form: &[(&str, &str)],
    ) -> Result<OAuthToken, OAuthError> {
        let response = self
            .http_client()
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
        json(response, OAUTH_STAGE).await.map_err(OAuthError::Other)
    }

    /// 交换 Xbox 与 Minecraft 令牌并校验已购买角色档案。
    pub(super) async fn minecraft_login(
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
        let (access_token, expires_at) = self.exchange_minecraft_ticket(&ticket).await?;
        let profile = self.minecraft_profile(&access_token).await?;
        let (uuid, account) =
            self.verified_account(profile, existing.map(|(account, _)| account))?;
        let tokens = launch_tokens(
            account.username.clone(),
            uuid,
            access_token,
            self.client_id.clone(),
        );

        Ok(MicrosoftLoginOutcome {
            account,
            tokens,
            refresh_token,
            expires_at,
            profile_id: uuid,
        })
    }

    async fn exchange_minecraft_ticket(&self, ticket: &RedactedSecret) -> DmcResult<(String, i64)> {
        // 以发起请求前的 `started_at` 计算过期时刻，宁可保守提前过期也绝不因网络往返耗时高估令牌剩余寿命。
        let started_at = Utc::now().timestamp();
        let response = send(
            self.http_client()
                .post(self.endpoints.minecraft_login.clone())
                .json(&json!({ "identityToken": ticket.expose_secret() })),
            "Minecraft 登录",
        )
        .await?;
        if !response.status().is_success() {
            return Err(minecraft_login_error(response).await);
        }
        let minecraft: MinecraftToken = json(response, "Minecraft 登录").await?;
        let expires_at = started_at
            .checked_add(minecraft.expires_in)
            .filter(|expires_at| *expires_at > Utc::now().timestamp())
            .ok_or_else(|| DmcError::auth_failed("Minecraft 返回的登录有效期有误。"))?;
        if minecraft.access_token.is_empty() {
            return Err(DmcError::auth_failed("Minecraft 未返回访问令牌。"));
        }
        Ok((minecraft.access_token, expires_at))
    }

    fn verified_account(
        &self,
        profile: MinecraftProfile,
        existing: Option<&AccountRecord>,
    ) -> DmcResult<(Uuid, AccountRecord)> {
        if profile.name.trim().is_empty() || profile.name.chars().any(char::is_control) {
            return Err(DmcError::auth_failed("Minecraft 返回的角色名有误。"));
        }
        let uuid = account_uuid(&profile.id)?;
        let mut account = if let Some(account) = existing {
            if account_uuid(&account.uuid)? != uuid {
                return Err(DmcError::auth_failed(
                    "微软账号返回了不同的 Minecraft 角色，请重新登录。",
                ));
            }
            let mut cloned = account.clone();
            if let Some(key) = &mut cloned.cred_key {
                *key = key.trim().to_owned();
            }
            cloned
        } else {
            let id = Uuid::new_v4().to_string();
            AccountRecord {
                cred_key: Some(format!("auth:{id}")),
                id,
                kind: self.kind(),
                username: String::new(),
                uuid: String::new(),
                ms_client_id: None,
                yggdrasil_api_url: None,
                skin_url: None,
                updated_at: String::new(),
            }
        };
        account.ms_client_id = self.client_id.clone();
        account.username = profile.name;
        account.uuid = uuid.simple().to_string();
        account.skin_url = active_skin_url(&profile.skins);
        account.updated_at = Utc::now().to_rfc3339();
        Ok((uuid, account))
    }

    async fn xbox_ticket(&self, oauth_token: &str) -> DmcResult<RedactedSecret> {
        let http = self.http_client();
        let response = send(
            http.post(self.endpoints.xbox_live.clone())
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
            http.post(self.endpoints.xsts.clone())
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
            self.http_client()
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

#[derive(Deserialize)]
/// 微软 OAuth 响应中的访问及刷新令牌。
pub(super) struct OAuthToken {
    access_token: String,
    refresh_token: Option<String>,
}

#[derive(Deserialize)]
struct XboxUserToken {
    #[serde(rename = "Token")]
    token: String,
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
    #[serde(default)]
    skins: Vec<MinecraftProfileSkin>,
}

#[derive(Deserialize)]
struct MinecraftProfileSkin {
    #[serde(default)]
    state: Option<String>,
    url: String,
}

/// 从正版角色档案提取生效皮肤地址，并将官方纹理站 `http://` 升级为 `https://` 以符合桌面端 CSP。
fn active_skin_url(skins: &[MinecraftProfileSkin]) -> Option<String> {
    skins
        .iter()
        .filter(|s| {
            s.state
                .as_deref()
                .is_some_and(|st| st.eq_ignore_ascii_case("ACTIVE"))
        })
        .chain(skins.iter())
        .find_map(|s| normalize_skin_url(&s.url))
}

fn normalize_skin_url(raw: &str) -> Option<String> {
    let mut url = Url::parse(raw.trim()).ok()?;
    if !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    match url.scheme() {
        "https" => Some(url.into()),
        "http" => {
            if url
                .host_str()
                .is_some_and(|h| h.eq_ignore_ascii_case("textures.minecraft.net"))
            {
                url.set_scheme("https").ok()?;
            }
            Some(url.into())
        }
        _ => None,
    }
}
