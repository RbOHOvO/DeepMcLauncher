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

use super::{launch_tokens, MicrosoftAuthProvider, MicrosoftLoginOutcome};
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

/// 微软设备码轮询和 OAuth 换票的内部错误分类。
pub(super) enum OAuthError {
    /// 设备授权仍在等待用户确认。
    Pending,
    /// 服务端要求降低轮询频率。
    SlowDown,
    /// 一次性设备码已经过期。
    Expired,
    /// 微软换票请求超时。
    Timeout,
    /// 其他已映射为应用错误的失败。
    Other(DmcError),
}

impl OAuthError {
    /// 转换成调用方可展示的登录错误。
    pub(super) fn into_error(self) -> DmcError {
        match self {
            Self::Pending => DmcError::auth_failed("微软授权尚未完成。"),
            Self::SlowDown => DmcError::network("微软授权请求过于频繁，请稍后重试。"),
            Self::Expired => DmcError::auth_failed("微软设备码已过期，请重新获取设备码。"),
            Self::Timeout => DmcError::network("微软授权换票超时，请检查网络后重试。"),
            Self::Other(error) => error,
        }
    }
}

/// 从微软的 OAuth 错误响应中识别授权失败原因。
pub(super) async fn oauth_error(response: reqwest::Response, stage: &str) -> OAuthError {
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

/// 将 Xbox / XSTS 返回的十进制 `XErr` 业务码精准映射为可操作的中文处置指引，避免玩家面对一串长数字无从下手。
pub(super) fn xbox_error_message(xerr: u64) -> Option<&'static str> {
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
        .find(|skin| {
            skin.state
                .as_deref()
                .is_some_and(|state| state.eq_ignore_ascii_case("ACTIVE"))
                && normalize_skin_url(&skin.url).is_some()
        })
        .or_else(|| {
            skins
                .iter()
                .find(|skin| normalize_skin_url(&skin.url).is_some())
        })
        .and_then(|skin| normalize_skin_url(&skin.url))
}

fn normalize_skin_url(raw: &str) -> Option<String> {
    let mut url = Url::parse(raw.trim()).ok()?;
    if !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    match url.scheme() {
        "https" => Some(url.into()),
        "http"
            if url
                .host_str()
                .is_some_and(|host| host.eq_ignore_ascii_case("textures.minecraft.net")) =>
        {
            url.set_scheme("https").ok()?;
            Some(url.into())
        }
        "http" => Some(url.into()),
        _ => None,
    }
}
