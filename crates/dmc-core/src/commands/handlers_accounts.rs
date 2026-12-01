//! 管理微软与外置账号登录；设备码会话保存在进程内，客户端仅持有一次性句柄。

use std::collections::BTreeMap;
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use ulid::Ulid;
use url::Url;
use uuid::Uuid;

use crate::auth::microsoft::MicrosoftDeviceLogin;
use crate::auth::yggdrasil::{parse_yggdrasil_url, YGGDRASIL_PRESETS};
use crate::types::RedactedSecret;
use crate::{DmcError, DmcResult};

use super::schema::{result, AccountId, Empty};
use super::schema_gui::{
    MicrosoftBrowserLoginParams, ParseYggdrasilShortcut, PollMicrosoftDeviceParams,
    StartMicrosoftDeviceParams, YggdrasilLoginParams,
};
use super::{check_cancel, Invocation};

const MAX_PENDING_DEVICE_SESSIONS: usize = 32;

/// 线程安全的内存设备码待轮询会话表，隔离保存敏感 `MicrosoftDeviceLogin` 并按过期时间自动清理。
#[derive(Default)]
pub(super) struct DeviceAuthSessions {
    inner: Mutex<BTreeMap<String, (Instant, MicrosoftDeviceLogin)>>,
}

impl DeviceAuthSessions {
    /// 登记一个新的待轮询微软设备码会话，返回不泄露 `device_code` 的一次性 `device_handle_id`。
    pub(super) fn insert(&self, session: MicrosoftDeviceLogin) -> String {
        let now = Instant::now();
        let ttl = Duration::from_secs(session.code().expires_in.max(1));
        let deadline = now.checked_add(ttl).unwrap_or(now);
        let handle_id = format!("dev_{}", Ulid::new());

        let mut map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        map.retain(|_, (exp, _)| *exp > now);
        if map.len() >= MAX_PENDING_DEVICE_SESSIONS {
            if let Some(oldest_key) = map
                .iter()
                .min_by_key(|(_, (exp, _))| *exp)
                .map(|(k, _)| k.clone())
            {
                map.remove(&oldest_key);
            }
        }
        map.insert(handle_id.clone(), (deadline, session));
        handle_id
    }

    /// 原子取出并消费指定的待轮询设备码会话（过期或不存在时返回 `NotFound`）。
    pub(super) fn take(&self, handle_id: &str) -> DmcResult<MicrosoftDeviceLogin> {
        let now = Instant::now();
        let mut map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        map.retain(|_, (exp, _)| *exp > now);
        map.remove(handle_id)
            .map(|(_, session)| session)
            .ok_or_else(|| {
                DmcError::not_found(
                    "微软设备码登录会话不存在、已过期或已被消费，请重新获取验证码。",
                )
            })
    }
}

/// 从 `config.toml` 移除指定账号、清理 `credentials.enc` 对应凭据并自动维护 `default_account_id`。
pub(super) async fn remove_account(ctx: Invocation<'_>, p: AccountId) -> DmcResult<Value> {
    check_cancel(&ctx.cancel)?;
    let removed = ctx.core().remove_account(&p.account_id).await?;
    let default_account_id = ctx
        .core()
        .with_config(|c| c.default_account_id.clone())
        .await;
    Ok(json!({
        "removed_account": removed,
        "default_account_id": default_account_id,
    }))
}

/// 执行微软正版 PKCE 本机回环浏览器登录并加密保存凭据。
pub(super) async fn login_microsoft_browser(
    ctx: Invocation<'_>,
    p: MicrosoftBrowserLoginParams,
) -> DmcResult<Value> {
    check_cancel(&ctx.cancel)?;
    let provider = ctx
        .core()
        .microsoft_provider_effective(p.client_id.as_deref())
        .await?;
    let session = provider.begin_browser_login().await?;
    open_system_browser(session.authorization_url())?;
    let outcome = session.complete(ctx.cancel.clone()).await?;
    let creds = outcome.credentials();
    let saved = ctx
        .core()
        .save_microsoft_login(outcome.account, &creds, p.set_as_default)
        .await?;
    result(saved)
}

/// 启动 8 位微软设备码流，将敏感会话暂存于内存表并仅返回 `device_handle_id` 与展示验证码。
pub(super) async fn start_microsoft_device(
    ctx: Invocation<'_>,
    p: StartMicrosoftDeviceParams,
) -> DmcResult<Value> {
    check_cancel(&ctx.cancel)?;
    let provider = ctx
        .core()
        .microsoft_provider_effective(p.client_id.as_deref())
        .await?;
    let session = provider.begin_device_login(ctx.cancel.clone()).await?;
    let code = session.code().clone();
    let verification_uri = code.verification_uri.to_string();
    let message = format!(
        "请在浏览器打开 {} 并输入验证码 {} 完成微软正版授权。",
        verification_uri, code.user_code
    );
    let handle_id = ctx.dispatcher.device_sessions.insert(session);
    Ok(json!({
        "device_handle_id": handle_id,
        "user_code": code.user_code,
        "verification_uri": verification_uri,
        "expires_in_secs": code.expires_in,
        "interval_secs": code.interval,
        "message": message,
    }))
}

/// 消费内存暂存的微软设备码会话，轮询完成 OAuth/Xbox/Minecraft 换票并落盘加密凭据。
pub(super) async fn poll_microsoft_device(
    ctx: Invocation<'_>,
    p: PollMicrosoftDeviceParams,
) -> DmcResult<Value> {
    check_cancel(&ctx.cancel)?;
    let session = ctx
        .dispatcher
        .device_sessions
        .take(p.device_handle_id.trim())?;
    let outcome = session.complete(ctx.cancel.clone()).await?;
    let creds = outcome.credentials();
    let saved = ctx
        .core()
        .save_microsoft_login(outcome.account, &creds, p.set_as_default)
        .await?;
    result(saved)
}

/// 返回内置第三方皮肤站（LittleSkin / Blessing Skin / Ely.by）一键预设列表。
pub(super) async fn yggdrasil_presets(_: Invocation<'_>, _: Empty) -> DmcResult<Value> {
    let presets: Vec<Value> = YGGDRASIL_PRESETS
        .iter()
        .map(|p| json!({ "name": p.name, "api_url": p.api_url }))
        .collect();
    Ok(Value::Array(presets))
}

/// 解析 `authlib-injector:yggdrasil-server:...` 拖拽快捷链接，并可选执行 ALI 探测获取元数据。
pub(super) async fn parse_yggdrasil_shortcut(
    ctx: Invocation<'_>,
    p: ParseYggdrasilShortcut,
) -> DmcResult<Value> {
    check_cancel(&ctx.cancel)?;
    let parsed = parse_yggdrasil_url(&p.shortcut_url)?;
    if p.discover {
        let server = ctx
            .core()
            .yggdrasil_auth()?
            .discover(&p.shortcut_url, ctx.cancel.clone())
            .await?;
        Ok(json!({
            "api_url": server.api_url().to_string(),
            "parsed_url": parsed.to_string(),
            "discovered": true,
            "resolved_origin": server.api_url().origin().ascii_serialization(),
            "cross_origin_redirect": server.cross_origin_redirect(),
            "server_name": server.display_metadata().server_name,
            "implementation_name": server.display_metadata().implementation_name,
            "skin_domains": server.display_metadata().skin_domains,
        }))
    } else {
        Ok(json!({
            "api_url": parsed.to_string(),
            "parsed_url": parsed.to_string(),
            "discovered": false,
            "resolved_origin": parsed.origin().ascii_serialization(),
            "cross_origin_redirect": false,
        }))
    }
}

/// 执行 Yggdrasil 外置皮肤站账密登录并加密保存令牌（密码进入处理器即登记脱敏且绝不持久化明文）。
pub(super) async fn login_yggdrasil(
    ctx: Invocation<'_>,
    p: YggdrasilLoginParams,
) -> DmcResult<Value> {
    if !p.password.is_empty() && p.password != "0" {
        ctx.core()
            .redactor()
            .try_register("yggdrasil_password", &p.password)?;
    }
    check_cancel(&ctx.cancel)?;
    let profile_id = p
        .profile_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(Uuid::parse_str)
        .transpose()
        .map_err(|_| DmcError::invalid_params("profile_id 不是合法 UUID。"))?;

    let provider = ctx.core().yggdrasil_auth()?;
    let server = provider.discover(&p.server_url, ctx.cancel.clone()).await?;
    let secret_pw = RedactedSecret::new(p.password);
    let login = provider
        .begin_login_with_confirmed_origin(
            &server,
            p.confirmed_api_origin.as_deref(),
            &p.username,
            &secret_pw,
            ctx.cancel.clone(),
        )
        .await?;
    let profiles = login.profiles().to_vec();
    let outcome = match login.complete(profile_id, ctx.cancel.clone()).await {
        Ok(ok) => ok,
        Err(err) if profile_id.is_none() && profiles.len() > 1 && err.hint.is_none() => {
            let hint = serde_json::to_string(&profiles).unwrap_or_default();
            return Err(err.with_hint(format!("available_profiles={hint}")));
        }
        Err(err) => return Err(err),
    };
    ctx.core()
        .save_account_with_credentials(
            outcome.account.clone(),
            &outcome.credentials,
            p.set_as_default,
        )
        .await?;
    result(outcome.account)
}

fn open_system_browser(url: &Url) -> DmcResult<()> {
    if !matches!(url.scheme(), "https" | "http") {
        return Err(DmcError::invalid_params("授权链接协议不受支持。"));
    }
    let raw = url.as_str();
    let (program, args): (&str, &[&str]) = if cfg!(target_os = "macos") {
        ("/usr/bin/open", &[raw])
    } else if cfg!(target_os = "windows") {
        ("rundll32.exe", &["url.dll,FileProtocolHandler", raw])
    } else {
        ("xdg-open", &[raw])
    };
    Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|_| {
            DmcError::auth_failed("无法拉起系统默认浏览器完成微软登录。")
                .with_hint("请改用 8 位微软设备码登录（auth.start_microsoft_device）。")
        })
}
