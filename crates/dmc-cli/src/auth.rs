//! 设备码登录的命令行入口，在同一客户端中展示验证码并等待授权。

use clap::Subcommand;
use dmc_cli::client::DmcClient;
use dmc_core::{CallRequest, DmcError, DmcResult};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

/// 账号登录命令。
#[derive(Debug, Subcommand)]
pub(super) enum Auth {
    /// 用浏览器验证设备码并登录微软账号。
    LoginMicrosoftDevice {
        /// 可选的微软 OAuth Client ID。
        #[arg(long)]
        client_id: Option<String>,
        /// 成功后设为默认账号。
        #[arg(long)]
        set_default: bool,
    },
}

#[derive(Deserialize)]
struct DevicePrompt {
    device_handle_id: String,
    verification_uri: String,
    user_code: String,
}

impl Auth {
    /// 发起设备授权，提示用户后等待核心完成轮询和账号保存。
    pub(super) async fn run(
        self,
        client: &DmcClient,
        cancel: CancellationToken,
    ) -> DmcResult<Value> {
        let Self::LoginMicrosoftDevice {
            client_id,
            set_default,
        } = self;
        let prompt = client
            .call(
                CallRequest {
                    command: "auth.start_microsoft_device".into(),
                    params: json!({"client_id": client_id}),
                    confirm_token: None,
                },
                cancel.clone(),
            )
            .await?;
        let prompt: DevicePrompt = serde_json::from_value(prompt)
            .map_err(|_| DmcError::internal("设备码登录响应缺少验证信息。"))?;
        eprintln!(
            "请在浏览器打开 {} 并输入验证码 {} 完成微软正版授权。",
            prompt.verification_uri, prompt.user_code
        );
        // 此命令消费设备会话，由核心按服务端给定的间隔轮询直至成功、到期或取消。
        client
            .call(
                CallRequest {
                    command: "auth.poll_microsoft_device".into(),
                    params: json!({
                        "device_handle_id": prompt.device_handle_id,
                        "set_as_default": set_default,
                    }),
                    confirm_token: None,
                },
                cancel,
            )
            .await
    }
}

#[cfg(test)]
#[path = "auth_tests.rs"]
mod tests;
