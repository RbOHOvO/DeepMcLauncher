//! Resolve bare Windows MCP commands to explicit executable or batch paths before spawn.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

pub(super) fn resolve(command: &str, overrides: &BTreeMap<String, String>) -> PathBuf {
    let program = Path::new(command);
    if program.file_name() != Some(program.as_os_str()) || program.extension().is_some() {
        return program.to_owned();
    }
    // Match the child's allowlisted environment, including case-insensitive explicit overrides.
    let env = |name: &str| {
        overrides
            .iter()
            .rev()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| OsString::from(value))
            .or_else(|| std::env::var_os(name))
    };
    let Some(path) = env("PATH") else {
        return program.to_owned();
    };
    let dirs: Vec<_> = std::env::split_paths(&path)
        .filter(|p| !p.as_os_str().is_empty())
        .collect();
    let native = program.with_extension("exe");
    if let Some(path) = dirs
        .iter()
        .map(|dir| dir.join(&native))
        .find(|p| p.is_file())
    {
        return path;
    }
    let pathext = env("PATHEXT").unwrap_or_else(|| ".COM;.CMD;.BAT".into());
    let pathext = pathext.to_string_lossy();
    for dir in dirs {
        for ext in pathext
            .split(';')
            .filter_map(|ext| ext.trim().strip_prefix('.'))
        {
            if ext.is_empty() || !ext.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
                continue;
            }
            let candidate = dir.join(program.with_extension(ext));
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    program.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bare_command_prefers_exe_then_uses_pathext_shim() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let shim = first.path().join("npx.cmd");
        let exe = second.path().join("npx.exe");
        std::fs::write(&shim, "").unwrap();
        std::fs::write(&exe, "").unwrap();
        let path = std::env::join_paths([first.path(), second.path()]).unwrap();
        let mut overrides = BTreeMap::from([
            ("Path".into(), path.into_string().unwrap()),
            ("Pathext".into(), ".cmd;.exe".into()),
        ]);
        assert_eq!(resolve("npx", &overrides), exe);
        std::fs::remove_file(exe).unwrap();
        assert_eq!(resolve("npx", &overrides), shim);
        overrides.insert("Pathext".into(), ".bat".into());
        assert_eq!(resolve("npx", &overrides), Path::new("npx"));
        let batch = second.path().join("npx.bat");
        std::fs::write(&batch, "").unwrap();
        assert_eq!(resolve("npx", &overrides), batch);
        assert_eq!(resolve(shim.to_str().unwrap(), &overrides), shim);
    }
}
