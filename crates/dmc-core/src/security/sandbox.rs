//! Instance-relative path validation for both existing files and new descendants.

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

/// Resolve an untrusted relative path against an existing, trusted instance root.
/// Both separators are recognized on every OS. The answer is a point-in-time path
/// for planning/classification. Sensitive I/O must operate relative to a verified
/// directory handle to avoid races with subsequent filesystem changes.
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

fn under_saves(path: &Path) -> bool {
    path.iter()
        .next()
        .and_then(|s| s.to_str())
        .is_some_and(|s| s.eq_ignore_ascii_case("saves"))
}

pub(super) fn resolve_target(
    root: &Path,
    relative: &Path,
    mode: SandboxAccessMode,
) -> DmcResult<ResolvedTarget> {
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
                // A dangling link exists to lstat, but not to canonicalize.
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
mod tests {
    use super::*;
    use crate::error::ErrorCode;
    use SandboxAccessMode::{CoreInternal, PlayerContent};

    #[test]
    fn validates_new_descendants_without_creating_them() {
        let root = tempfile::tempdir().unwrap();
        let result =
            resolve_in_sandbox(root.path(), r"config\new/deep/a.toml", PlayerContent).unwrap();
        assert_eq!(
            result,
            root.path()
                .canonicalize()
                .unwrap()
                .join("config/new/deep/a.toml")
        );
        assert!(!result.exists());
    }

    #[test]
    fn rejects_cross_platform_and_ambiguous_paths_even_for_internal_callers() {
        let root = tempfile::tempdir().unwrap();
        for relative in [
            "",
            ".",
            "./",
            "/",
            "../config",
            "mods/a/../b",
            r"mods\..\b",
            "/host",
            r"C:\host",
            r"C:host",
            r"\\host\share",
            r"\\?\UNC\server\share",
            r"\\?\C:\host",
            r"\\.\pipe\x",
            "mods/file:stream",
            "config/x\0y",
            "mods/nUl.jar",
            "config/COM1",
            "config/lpt³.old",
            "Saves./a",
            "MODS /a",
        ] {
            assert_eq!(
                resolve_in_sandbox(root.path(), relative, CoreInternal)
                    .unwrap_err()
                    .code,
                ErrorCode::SandboxViolation,
                "{relative:?}"
            );
        }
    }

    #[test]
    fn player_content_only_opens_player_files() {
        let root = tempfile::tempdir().unwrap();
        for relative in [
            "SAVES/world",
            "Instance.Toml",
            ".DMC",
            ".dmc/snapshots/new",
            ".DMC/pending_op.json",
            ".DMC/Sessions/id",
            ".dmc/future_ledger",
            "options.txt/child",
            "other",
            ".dmc/PROJECT.md/child",
        ] {
            assert_eq!(
                resolve_in_sandbox(root.path(), relative, PlayerContent)
                    .unwrap_err()
                    .code,
                ErrorCode::SandboxViolation,
                "{relative}"
            );
            assert!(resolve_in_sandbox(root.path(), relative, CoreInternal).is_ok());
        }
        for relative in [".dmc/PROJECT.md", "mods/a.jar", "options.txt", "config/x"] {
            assert!(resolve_in_sandbox(root.path(), relative, PlayerContent).is_ok());
        }
    }

    #[cfg(unix)]
    #[test]
    fn rejects_existing_and_dangling_link_escapes_and_protected_aliases() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        for dir in ["config", ".dmc/sessions", "SaVes"] {
            fs::create_dir_all(root.path().join(dir)).unwrap();
        }
        for (name, destination) in [
            ("outside", outside.path().to_owned()),
            ("dangling", outside.path().join("missing")),
            ("worlds", root.path().join("SaVes")),
            ("private", root.path().join(".dmc/sessions")),
        ] {
            symlink(destination, root.path().join("config").join(name)).unwrap();
            let relative = format!("config/{name}/future/file");
            assert_eq!(
                resolve_in_sandbox(root.path(), relative, PlayerContent)
                    .unwrap_err()
                    .code,
                ErrorCode::SandboxViolation
            );
        }
        symlink(root.path().join("config"), root.path().join("config/alias")).unwrap();
        assert!(resolve_in_sandbox(root.path(), "config/alias/file", PlayerContent).is_ok());
    }
}
