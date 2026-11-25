//! Interactive Yggdrasil login, profile selection and account creation.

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
                self.http_client()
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
