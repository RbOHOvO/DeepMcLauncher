//! 将 OAuth、Xbox/XSTS 与 Minecraft 换票失败响应映射为可操作的登录诊断。

use crate::auth::unexpected_status;
use crate::error::DmcError;
use reqwest::StatusCode;
use serde::Deserialize;

/// 微软设备码轮询和 OAuth 换票的内部错误分类。
pub(super) enum OAuthError {
    Pending,
    SlowDown,
    Expired,
    Timeout,
    Other(DmcError),
}

impl OAuthError {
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
    let body = crate::auth::json::<OAuthErrorResponse>(response, stage)
        .await
        .ok();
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

pub(super) async fn minecraft_login_error(response: reqwest::Response) -> DmcError {
    let status = response.status();
    if status == StatusCode::FORBIDDEN {
        let msg = "Minecraft 登录失败（HTTP 403）。";
        let bytes = crate::auth::read_bytes_bounded(response, 64 * 1024, msg, msg)
            .await
            .unwrap_or_default();
        let text = String::from_utf8_lossy(&bytes);
        if text.contains("Invalid app registration") || text.contains("AppRegInfo") {
            return DmcError::auth_failed("当前微软 Client ID 尚未通过 Mojang API 白名单审核。")
                .with_hint(
                    "请前往 https://aka.ms/mce-reviewappid 提交该 Entra 应用审核，或在账号高级设置中改用已过审的 Client ID。",
                );
        }
    }
    unexpected_status("Minecraft 登录", status)
}

pub(super) async fn xbox_error(response: reqwest::Response, stage: &str) -> DmcError {
    let status = response.status();
    let body = crate::auth::json::<XboxErrorResponse>(response, stage)
        .await
        .ok();
    body.and_then(|body| body.xerr)
        .and_then(xbox_error_message)
        .map_or_else(|| unexpected_status(stage, status), DmcError::auth_failed)
}

/// 将 Xbox / XSTS 返回的十进制 `XErr` 业务码精准映射为可操作的中文处置指引，避免玩家面对一串长数字无从下手。
pub(super) fn xbox_error_message(xerr: u64) -> Option<&'static str> {
    match xerr {
        2148916227 => Some("该微软账号已被 Xbox Live 封禁，无法登录 Minecraft 正版服务。"),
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
struct XboxErrorResponse {
    #[serde(rename = "XErr")]
    xerr: Option<u64>,
}

#[cfg(test)]
#[path = "token_errors_tests.rs"]
mod tests;
