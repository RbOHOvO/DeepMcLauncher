//! Yggdrasil 交互式账密登录、多角色选择绑定与账号记录生成。
//!
//! 支持一账多角色的皮肤站流程：玩家输入邮箱/用户名与密码后先调 `begin_login` 拉取候选角色列表（密码仅在本次请求使用，
//! 绝不落盘保存）；若服务端返回未绑定角色的令牌，再在 `complete` 中通过 `/authserver/refresh` 绑定玩家所选角色。

use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{auth_url, launch_tokens, token_response, YggdrasilAuthProvider, YggdrasilServer};
use crate::auth::{cancellable, send, AuthCredentials};
use crate::error::{DmcError, DmcResult};
use crate::types::{AccountKind, AccountRecord, LaunchAuthTokens, RedactedSecret};

impl YggdrasilAuthProvider {
    /// 提交外置账号密码完成初步认证并返回可选角色列表（明文密码仅用于本次请求，绝不持久化）。
    pub async fn begin_login(
        &self,
        server: &YggdrasilServer,
        username: &str,
        password: &RedactedSecret,
        cancel: CancellationToken,
    ) -> DmcResult<YggdrasilLogin> {
        self.begin_login_with_confirmed_origin(server, None, username, password, cancel)
            .await
    }

    /// 仅在原始源未变更或与用户明确确认的最终源一致时提交密码。
    pub async fn begin_login_with_confirmed_origin(
        &self,
        server: &YggdrasilServer,
        confirmed_api_origin: Option<&str>,
        username: &str,
        password: &RedactedSecret,
        cancel: CancellationToken,
    ) -> DmcResult<YggdrasilLogin> {
        cancellable(&cancel, async {
            server.require_confirmed_origin(confirmed_api_origin)?;
            if username.trim().is_empty() || password.expose_secret().is_empty() {
                return Err(DmcError::auth_failed("请输入外置登录账号和密码。"));
            }
            let client_token = RedactedSecret::new(Uuid::new_v4().simple().to_string());
            let response = send(
                self.endpoint_client(&server.api_url, &server.api_url)?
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

    /// 快捷一步登录：自动选用服务端默认绑定角色或账号下的唯一角色；多角色账号请用 `begin_login` 弹窗选择。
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
}

/// 已通过外置账密校验、等待确认或绑定具体角色的中间登录会话。
pub struct YggdrasilLogin {
    provider: YggdrasilAuthProvider,
    server: YggdrasilServer,
    access_token: RedactedSecret,
    client_token: RedactedSecret,
    selected_profile: Option<YggdrasilProfile>,
    profiles: Vec<YggdrasilProfile>,
}

impl YggdrasilLogin {
    /// 返回该外置账号下可供选择的角色列表。
    pub fn profiles(&self) -> &[YggdrasilProfile] {
        &self.profiles
    }

    /// 确认或向皮肤站绑定 `profile_id` 对应的角色，生成最终账号记录与加密存储凭据包。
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
                ms_client_id: None,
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

/// Yggdrasil 外置登录成功并选定角色后的最终输出产物。
#[derive(Debug)]
pub struct YggdrasilLoginOutcome {
    /// 可写入 `config.toml` 的账号摘要记录。
    pub account: AccountRecord,
    /// 包含 `-javaagent` 参数的立即可用启动令牌。
    pub tokens: LaunchAuthTokens,
    /// 需以 `account.cred_key` 为键加密存入 `AuthCredentialStore` 的私密令牌包。
    pub credentials: AuthCredentials,
}

/// Yggdrasil 皮肤站账号下的单个可选游戏角色（UUID 与角色名）。
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct YggdrasilProfile {
    /// 无连字符序列化格式的 128 位角色 UUID。
    #[serde(with = "uuid::serde::simple")]
    pub id: Uuid,
    /// 皮肤站返回的角色名称。
    pub name: String,
}
