//! Validate runtime archive members and relative symbolic link destinations before extraction.

use crate::mc::pool::valid_segment;
use crate::{DmcError, DmcResult};
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

pub(crate) fn safe_join_relative(base: &Path, rel: &Path) -> DmcResult<PathBuf> {
    let invalid =
        || DmcError::sandbox_violation(format!("unsafe archive entry path: {}", rel.display()));
    let mut relative = PathBuf::new();
    for component in rel.components() {
        match component {
            Component::Normal(name) if name.to_str().is_some_and(valid_segment) => {
                relative.push(name)
            }
            Component::CurDir => {}
            _ => return Err(invalid()),
        }
    }
    if relative.as_os_str().is_empty() {
        return Err(invalid());
    }
    Ok(base.join(relative))
}

/// 词法路径栈模拟校验相对软链：拒绝绝对目标与任何弹出越出 `root_dir` 的 `..` 跳转。
pub(crate) fn validate_symlink_target_in_root(
    root_dir: &Path,
    link_path: &Path,
    raw_target: &str,
) -> DmcResult<()> {
    if raw_target.trim().is_empty() {
        return Err(DmcError::sandbox_violation("empty symlink target rejected"));
    }
    let rel_link = link_path.strip_prefix(root_dir).map_err(|_| {
        DmcError::sandbox_violation(format!("symlink outside root: {}", link_path.display()))
    })?;
    let mut stack: Vec<OsString> = rel_link
        .parent()
        .into_iter()
        .flat_map(Path::components)
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_os_string()),
            _ => None,
        })
        .collect();

    for comp in Path::new(raw_target).components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(seg) => stack.push(seg.to_os_string()),
            Component::ParentDir if stack.pop().is_none() => {
                return Err(DmcError::sandbox_violation(format!(
                    "symlink target `{raw_target}` escapes runtime directory"
                )));
            }
            Component::ParentDir => {}
            Component::RootDir | Component::Prefix(_) => {
                return Err(DmcError::sandbox_violation(format!(
                    "absolute symlink target `{raw_target}` rejected"
                )));
            }
        }
    }
    Ok(())
}
