//! 实例沙盒相对路径规范化与防逃逸校验（`resolve_in_sandbox`，守卫 INV-03）。
//!
//! 同时支持「已存在目标」与「尚不存在的待写子路径」：逐级对已存在前缀做 `lstat` + `canonicalize`
//! 拦截软链/目录交接点逃逸、悬空软链、Windows 保留设备名及 `..` 穿越，并对 `saves/` 做大小写不敏感保护。

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use crate::error::{DmcError, DmcResult};
use crate::types::SandboxAccessMode;

fn violation() -> DmcError {
    DmcError::sandbox_violation("The path is outside the permitted instance content.")
}

fn windows_device(component: &str) -> bool {
    let stem = component.split('.').next().unwrap_or("").trim_end();
    let upper = stem.to_ascii_uppercase();
    if matches!(
        upper.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return true;
    }
    upper
        .strip_prefix("COM")
        .or_else(|| upper.strip_prefix("LPT"))
        .is_some_and(|suffix| {
            matches!(
                suffix,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
}

fn player_content(relative: &Path) -> bool {
    let mut parts = relative.iter();
    let Some(first) = parts.next().and_then(|s| s.to_str()) else {
        return false;
    };
    match first.to_ascii_lowercase().as_str() {
        "mods" | "config" | "defaultconfigs" | "kubejs" | "datapacks" | "resourcepacks"
        | "shaderpacks" | "screenshots" => true,
        "options.txt" => parts.next().is_none(),
        ".dmc" => {
            parts
                .next()
                .and_then(|s| s.to_str())
                .is_some_and(|name| name.eq_ignore_ascii_case("PROJECT.md"))
                && parts.next().is_none()
        }
        _ => false,
    }
}

/// 在受信任实例根目录 `root` 内安全解析不可信相对路径 `relative`（跨平台统一识别 `/` 与 `\`）。
///
/// - `PlayerContent` 模式仅放行 `mods/`、`config/`、`kubejs/`、`options.txt`、`.dmc/PROJECT.md` 等玩家白名单区，硬拒 `saves/`；
/// - 逐段检查已存在祖先并做 `canonicalize`，任何指向 `root` 之外或悬空的软链/重解析点均立即返回 `SANDBOX_VIOLATION`。
pub fn resolve_in_sandbox(
    root: &Path,
    relative: impl AsRef<Path>,
    mode: SandboxAccessMode,
) -> DmcResult<PathBuf> {
    Ok(resolve_target(root, relative.as_ref(), mode)?.path)
}

pub(super) struct ResolvedTarget {
    path: PathBuf,
    pub(super) touches_saves: bool,
}

// 大小写不敏感匹配 `saves/`，覆盖 macOS APFS 与 Windows NTFS 下的 `Saves` / `SAVES` 别名。
fn under_saves(path: &Path) -> bool {
    path.iter()
        .next()
        .and_then(|s| s.to_str())
        .is_some_and(|s| s.eq_ignore_ascii_case("saves"))
}

/// Normalize a relative sandbox path and enforce the player-content allowlist before handle traversal.
pub(crate) fn sandbox_relative(relative: &Path, mode: SandboxAccessMode) -> DmcResult<PathBuf> {
    let relative = relative.to_str().ok_or_else(violation)?;
    if relative.is_empty() || relative.starts_with(['/', '\\']) {
        return Err(violation());
    }
    let mut clean = PathBuf::new();
    for component in relative.split(['/', '\\']) {
        match component {
            "" | "." => continue,
            ".." => return Err(violation()),
            _ if component.contains([':', '\0'])
                || component.ends_with(['.', ' '])
                || windows_device(component) =>
            {
                return Err(violation())
            }
            _ => clean.push(component),
        }
    }
    if clean.as_os_str().is_empty()
        || (mode == SandboxAccessMode::PlayerContent && !player_content(&clean))
    {
        return Err(violation());
    }

    Ok(clean)
}

pub(super) fn resolve_target(
    root: &Path,
    relative: &Path,
    mode: SandboxAccessMode,
) -> DmcResult<ResolvedTarget> {
    let clean = sandbox_relative(relative, mode)?;
    let root = root.canonicalize()?;
    if !root.is_dir() {
        return Err(violation());
    }
    let mut touches_saves = under_saves(&clean);
    let mut target = root.clone();
    let mut parts = clean.iter().peekable();
    while let Some(component) = parts.next() {
        target.push(component);
        match fs::symlink_metadata(&target) {
            Ok(_) => {
                // 悬空软链在 lstat (symlink_metadata) 下存在，但 canonicalize 会失败，从而在此被精准拦截。
                target = target.canonicalize().map_err(|_| violation())?;
                let physical = target.strip_prefix(&root).map_err(|_| violation())?;
                touches_saves |= under_saves(physical);
                if (mode == SandboxAccessMode::PlayerContent && touches_saves)
                    || (parts.peek().is_some() && !target.is_dir())
                {
                    return Err(violation());
                }
            }
            Err(err) if err.kind() == ErrorKind::NotFound => {
                // 首个尚不存在的子节点：父目录已完成真实路径校验，安全拼接剩余已清洗的纯相对段。
                target.extend(parts);
                break;
            }
            Err(err) => return Err(err.into()),
        }
    }

    let physical = target.strip_prefix(&root).map_err(|_| violation())?;
    if physical.as_os_str().is_empty()
        || (mode == SandboxAccessMode::PlayerContent && !player_content(physical))
    {
        return Err(violation());
    }
    Ok(ResolvedTarget {
        path: target,
        touches_saves,
    })
}

#[cfg(test)]
#[path = "tests/sandbox.rs"]
mod tests;
