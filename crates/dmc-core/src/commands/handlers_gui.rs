//! 前端 GUI 系统磁盘、回收区、镜像与代理凭据及三类完整账号登录指令处理器。
//!
//! 守住 INV-03 / INV-04：代理密码与外置密码在进入处理器瞬间登记至 `Redactor` 且绝不回显明文；
//! 8 位微软设备码的原始敏感 `device_code` 仅留存于进程内 `DeviceAuthSessions`，对外只暴露 `device_handle_id`。

use std::collections::BTreeMap;
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use chrono::Utc;
use serde_json::{json, Value};
use sysinfo::Disks;
use ulid::Ulid;
use url::Url;
use uuid::Uuid;

use crate::auth::microsoft::MicrosoftDeviceLogin;
use crate::auth::normalize_proxy_cred_key;
use crate::auth::yggdrasil::{parse_yggdrasil_url, YGGDRASIL_PRESETS};
use crate::storage::{TRASH_MAX_AGE_SECS, TRASH_MAX_BYTES};
use crate::types::{RedactedSecret, RiskLevel};
use crate::{DmcError, DmcResult};

use super::schema::{result, AccountId, Empty};
use super::schema_gui::{
    MicrosoftBrowserLoginParams, ParseYggdrasilShortcut, PollMicrosoftDeviceParams,
    SetMirrorEnabled, SetProxyCredentials, StartMicrosoftDeviceParams, TrashEvictParams,
    YggdrasilLoginParams,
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

/// 列出宿主机各挂载盘可用/总容量，以及当前 `app_dir`、`data_root` 与回收区字节汇总。
pub(super) async fn system_disk_space(ctx: Invocation<'_>, _: Empty) -> DmcResult<Value> {
    check_cancel(&ctx.cancel)?;
    let (app_dir, data_root) = match ctx.core().paths() {
        Ok(paths) => (Some(paths.app_dir.clone()), Some(paths.data_root.clone())),
        Err(_) => (None, ctx.core().config_snapshot().await.data_root),
    };
    let trash_bytes = match ctx.core().db() {
        Ok(db) => db.total_trash_bytes()?,
        Err(_) => 0,
    };
    let disks = tokio::task::spawn_blocking(|| {
        let refreshed = Disks::new_with_refreshed_list();
        refreshed
            .list()
            .iter()
            .map(|d| {
                json!({
                    "name": d.name().to_string_lossy(),
                    "mount_point": d.mount_point(),
                    "available_bytes": d.available_space(),
                    "total_bytes": d.total_space(),
                })
            })
            .collect::<Vec<_>>()
    })
    .await
    .map_err(|err| DmcError::internal(format!("磁盘空间探测任务异常: {err}")))?;

    Ok(json!({
        "disks": disks,
        "app_dir": app_dir,
        "data_root": data_root,
        "trash_bytes": trash_bytes,
    }))
}

/// 列出本地回收区全部条目、当前总占用字节数及默认配额上限。
pub(super) async fn trash_list(ctx: Invocation<'_>, _: Empty) -> DmcResult<Value> {
    check_cancel(&ctx.cancel)?;
    let db = ctx.core().db()?.clone();
    let (entries, total_bytes) = tokio::task::spawn_blocking(move || -> DmcResult<_> {
        Ok((db.list_trash_entries()?, db.total_trash_bytes()?))
    })
    .await
    .map_err(|err| DmcError::internal(format!("读取回收区列表失败: {err}")))??;

    Ok(json!({
        "entries": entries,
        "total_bytes": total_bytes,
        "max_bytes": TRASH_MAX_BYTES,
        "max_age_secs": TRASH_MAX_AGE_SECS,
    }))
}

/// 按容量配额与保留期执行回收区淘汰（自动豁免 `pending_op.json`、在途回滚租约并优先保留绝版本地 Mod）。
pub(super) async fn trash_evict(ctx: Invocation<'_>, p: TrashEvictParams) -> DmcResult<Value> {
    check_cancel(&ctx.cancel)?;
    let max_bytes = p.max_bytes.unwrap_or(TRASH_MAX_BYTES);
    let max_age_secs = p.max_age_secs.unwrap_or(TRASH_MAX_AGE_SECS);
    if max_age_secs < 0 {
        return Err(DmcError::invalid_params("max_age_secs 不能为负数。"));
    }
    let trash = ctx.core().trash_store()?;
    let now_unix = Utc::now().timestamp();
    let report =
        tokio::task::spawn_blocking(move || trash.evict(max_bytes, max_age_secs, now_unix))
            .await
            .map_err(|err| DmcError::internal(format!("回收区淘汰任务失败: {err}")))??;

    Ok(json!({
        "evicted_entries": report.evicted_entries,
        "evicted_bytes": report.evicted_bytes,
        "remaining_bytes": report.remaining_bytes,
    }))
}

/// 动态启用或禁用指定下载镜像（关闭 BMCLAPI 时立即取消在途镜像连接并无缝回退官方源）。
pub(super) async fn set_mirror_enabled(
    ctx: Invocation<'_>,
    p: SetMirrorEnabled,
) -> DmcResult<Value> {
    check_cancel(&ctx.cancel)?;
    ctx.core()
        .set_mirror_enabled(p.mirror_id.trim(), p.enabled)
        .await?;
    let mirrors = ctx.core().config_snapshot().await.mirrors;
    Ok(json!({
        "mirror_id": p.mirror_id.trim(),
        "enabled": p.enabled,
        "mirrors": mirrors,
    }))
}

/// 经 L2 确认后将代理用户名与密码加密写入 `credentials.enc`，全程登记至 `Redactor` 且零明文回显。
pub(super) async fn set_proxy_credentials(
    ctx: Invocation<'_>,
    p: SetProxyCredentials,
) -> DmcResult<Value> {
    if !p.password.is_empty() && p.password != "0" {
        ctx.core().redactor().register("proxy_auth", &p.password);
    }
    let key = normalize_proxy_cred_key(&p.cred_key)?.to_owned();
    if p.username.trim().is_empty() || p.password.is_empty() {
        return Err(DmcError::invalid_params("代理用户名与密码不能为空。"));
    }
    ctx.authorize(RiskLevel::Confirm, &key, "保存或更新网络代理账号密码。")
        .await?;
    check_cancel(&ctx.cancel)?;

    let saved_key = ctx
        .core()
        .save_proxy_credentials(&key, &p.username, RedactedSecret::new(p.password))
        .await?;
    Ok(json!({ "cred_key": saved_key }))
}

/// 从 `config.toml` 移除指定账号、清理 `credentials.enc` 对应凭据并自动维护 `default_account_id`。
pub(super) async fn remove_account(ctx: Invocation<'_>, p: AccountId) -> DmcResult<Value> {
    check_cancel(&ctx.cancel)?;
    let removed = ctx.core().remove_account(&p.account_id).await?;
    let default_account_id = ctx.core().config_snapshot().await.default_account_id;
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
    let provider = ctx.core().microsoft_provider(p.client_id.as_deref())?;
    let session = provider.begin_browser_login().await?;
    open_system_browser(session.authorization_url())?;
    let outcome = session.complete(ctx.cancel.clone()).await?;
    ctx.core()
        .save_account_with_credentials(
            outcome.account.clone(),
            &outcome.credentials(),
            p.set_as_default,
        )
        .await?;
    result(outcome.account)
}

/// 启动 8 位微软设备码流，将敏感会话暂存于内存表并仅返回 `device_handle_id` 与展示验证码。
pub(super) async fn start_microsoft_device(
    ctx: Invocation<'_>,
    p: StartMicrosoftDeviceParams,
) -> DmcResult<Value> {
    check_cancel(&ctx.cancel)?;
    let provider = ctx.core().microsoft_provider(p.client_id.as_deref())?;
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
    ctx.core()
        .save_account_with_credentials(
            outcome.account.clone(),
            &outcome.credentials(),
            p.set_as_default,
        )
        .await?;
    result(outcome.account)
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
            .register("yggdrasil_password", &p.password);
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
    let mut cmd = if cfg!(target_os = "macos") {
        let mut c = Command::new("/usr/bin/open");
        c.arg(raw);
        c
    } else if cfg!(target_os = "windows") {
        let mut c = Command::new("rundll32.exe");
        c.args(["url.dll,FileProtocolHandler", raw]);
        c
    } else {
        let mut c = Command::new("xdg-open");
        c.arg(raw);
        c
    };
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|_| {
            DmcError::auth_failed("无法拉起系统默认浏览器完成微软登录。")
                .with_hint("请改用 8 位微软设备码登录（auth.start_microsoft_device）。")
        })
}
