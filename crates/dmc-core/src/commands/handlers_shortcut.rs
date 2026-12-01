//! 跨平台桌面快捷启动方式生成处理器（`instance.create_shortcut`）。
//!
//! 严格守住 `INV-03` 与 `INV-04`：写入宿主机桌面或指定目录强制走 L3 60s 红框审批，
//! 脚本仅调用 `dmc launch <instance_id>`，不含任何明文令牌或未转义注入字符。

use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::error::{DmcError, DmcResult};
use crate::security::{evaluate_risk, RiskTarget};
use crate::storage::dir_handle::BoundDir;
use crate::storage::validate_id;

use super::path_utils::{expand_tilde, home_dir_fallback};
use super::schema_extra::CreateShortcutParams;
use super::{check_cancel, Invocation};

/// 支持生成桌面快捷启动方式的目标操作系统。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ShortcutPlatform {
    MacOs,
    Windows,
    Linux,
}

impl ShortcutPlatform {
    /// 返回当前编译目标对应的快捷方式平台。
    pub(crate) fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::MacOs
        } else if cfg!(windows) {
            Self::Windows
        } else {
            Self::Linux
        }
    }

    /// 返回平台标识字符串（`"macos"` / `"windows"` / `"linux"`）。
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::MacOs => "macos",
            Self::Windows => "windows",
            Self::Linux => "linux",
        }
    }

    /// 返回快捷启动文件扩展名（不含点）。
    pub(crate) fn extension(self) -> &'static str {
        match self {
            Self::MacOs => "command",
            Self::Windows => "bat",
            Self::Linux => "desktop",
        }
    }
}

/// 在桌面或指定宿主机目录创建调用 `dmc launch <instance_id>` 的快捷启动脚本（L3 审批保护）。
pub(super) async fn create_shortcut(
    ctx: Invocation<'_>,
    p: CreateShortcutParams,
) -> DmcResult<Value> {
    check_cancel(&ctx.cancel)?;
    validate_id(&p.instance_id)?;

    let raw_dir = match p.target_dir {
        Some(dir) if !dir.as_os_str().is_empty() => expand_tilde(&dir)?,
        _ => home_dir_fallback()
            .ok_or_else(|| DmcError::invalid_params("无法解析用户主目录，请显式指定 target_dir。"))?
            .join("Desktop"),
    };
    if !raw_dir.is_absolute() {
        return Err(DmcError::invalid_params(
            "target_dir 必须是绝对路径（支持 ~/ 开头）。",
        ));
    }

    ctx.dispatcher.require_approval_channel()?;
    let instance = ctx.core().load_instance_async(&p.instance_id).await?;
    let platform = ShortcutPlatform::current();
    let display_name = p
        .shortcut_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&instance.name);
    let safe_stem = sanitize_shortcut_name(display_name, &instance.id);
    let file_name = format!("{safe_stem}.{}", platform.extension());

    let (target_dir, display_path) = {
        let canonical = tokio::fs::canonicalize(&raw_dir)
            .await
            .map_err(|_| DmcError::not_found("目标目录不存在，请确认目录路径。"))?;
        if !tokio::fs::metadata(&canonical)
            .await
            .is_ok_and(|m| m.is_dir())
        {
            return Err(DmcError::invalid_params("target_dir 必须指向有效目录。"));
        }
        (canonical.clone(), canonical.join(&file_name))
    };

    let risk = evaluate_risk(
        "instance.create_shortcut",
        RiskTarget::HostPath(&display_path),
    )?;
    ctx.authorize(
        risk,
        &display_path.display().to_string(),
        &format!(
            "在目标目录为「{}」创建桌面快捷启动方式，可能覆盖同名文件。",
            instance.name
        ),
    )
    .await?;
    check_cancel(&ctx.cancel)?;

    let contents = build_shortcut_script(platform, display_name, &instance.id)?;
    let instance_id = instance.id.clone();
    let written_path = tokio::task::spawn_blocking(move || -> DmcResult<PathBuf> {
        let bound_target = BoundDir::open(&target_dir)?.file(Path::new(&file_name))?;
        bound_target.replace(|file| {
            file.write_all(contents.as_bytes())?;
            #[cfg(unix)]
            if matches!(platform, ShortcutPlatform::MacOs | ShortcutPlatform::Linux) {
                use std::os::unix::fs::PermissionsExt;
                file.set_permissions(std::fs::Permissions::from_mode(0o755))?;
            }
            Ok(())
        })?;
        Ok(bound_target.path())
    })
    .await
    .map_err(|err| DmcError::internal(format!("创建快捷方式任务异常：{err}")))??;

    Ok(json!({
        "instance_id": instance_id,
        "shortcut_path": written_path,
        "platform": platform.label(),
    }))
}

/// 清洗快捷方式文件名，移除路径分隔符、控制字符与非法字符，并规避 Windows 保留设备名。
pub(crate) fn sanitize_shortcut_name(raw: &str, fallback_id: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| !c.is_control())
        .map(|c| match c {
            '/' | '\\' | ':' | '<' | '>' | '"' | '|' | '?' | '*' => '_',
            other => other,
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.').trim();
    let truncated: String = trimmed.chars().take(80).collect();
    let final_trim = truncated.trim().trim_matches('.').trim();
    let stem = final_trim.split('.').next().unwrap_or_default().trim();
    let is_windows_device = matches!(
        stem.to_ascii_uppercase().as_str(),
        "CON" | "NUL" | "AUX" | "PRN"
    ) || (stem.len() == 4
        && stem.as_bytes()[3].is_ascii_digit()
        && (stem.as_bytes()[..3].eq_ignore_ascii_case(b"COM")
            || stem.as_bytes()[..3].eq_ignore_ascii_case(b"LPT")));
    if final_trim.is_empty() || is_windows_device {
        fallback_id.to_owned()
    } else {
        final_trim.to_owned()
    }
}

/// 构造指定平台的纯文本快捷启动脚本（零明文令牌、单引号安全转义实例 ID）。
pub(crate) fn build_shortcut_script(
    platform: ShortcutPlatform,
    display_name: &str,
    instance_id: &str,
) -> DmcResult<String> {
    validate_id(instance_id)?;
    let quoted_posix = format!("'{}'", instance_id.replace('\'', "'\\''"));
    let script = match platform {
        ShortcutPlatform::MacOs => format!(
            "#!/bin/sh\n# DeepMinecraft desktop shortcut\nexec dmc launch {quoted_posix}\n"
        ),
        ShortcutPlatform::Windows => format!(
            "@echo off\r\nsetlocal EnableExtensions DisableDelayedExpansion\r\ndmc launch \"{instance_id}\"\r\n"
        ),
        ShortcutPlatform::Linux => {
            let clean_name: String = display_name
                .chars()
                .filter(|c| !c.is_control())
                .take(100)
                .collect();
            let desktop_name = if clean_name.trim().is_empty() {
                instance_id
            } else {
                clean_name.trim()
            };
            format!(
                "[Desktop Entry]\nType=Application\nVersion=1.0\nName={desktop_name}\nComment=Launch Minecraft via DeepMinecraft\nExec=dmc launch {quoted_posix}\nTerminal=false\nCategories=Game;\n"
            )
        }
    };
    Ok(script)
}
