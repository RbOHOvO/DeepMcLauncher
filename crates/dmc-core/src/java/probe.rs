//! 本机与 `<DataRoot>/pool/runtimes/` 公共池 Java 可执行文件扫描及 `java -version` 输出解析。
//! Local and managed Java binary discovery and version output parsing.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::process::Command;

use crate::error::{DmcError, DmcResult};
use crate::types::{JavaRuntimeInfo, TargetArch};

pub use super::platform::{
    detect_rosetta_status, HostOs, HostPlatform, RosettaStatus, ROSETTA_INSTALL_CMD,
};

/// Parsed fields from `java -version` or `java -XshowSettings:properties -version`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedJavaVersion {
    pub major_version: u32,
    pub full_version: String,
    pub arch: Option<TargetArch>,
    pub vendor: String,
}

/// Parses a Java version string such as `"1.8.0_412"`, `"17.0.12"`, `"21.0.5"`, or `"25.0.1"`.
pub fn parse_java_major_from_version_str(version: &str) -> Option<u32> {
    let trimmed = version.trim().trim_matches('"');
    if trimmed.is_empty() {
        return None;
    }

    // Legacy Java 1.x numbering (e.g. "1.8.0_412" -> 8, "1.7.0_80" -> 7).
    if let Some(rest) = trimmed.strip_prefix("1.") {
        let minor_part = rest.split(['.', '_', '-', '+']).next()?;
        return minor_part.parse::<u32>().ok().filter(|&v| v > 0);
    }

    // Modern JEP 223 / 322 numbering (e.g. "17.0.12", "21.0.5", "25-ea", "29.0.1").
    let major_part = trimmed.split(['.', '_', '-', '+']).next()?;
    major_part.parse::<u32>().ok().filter(|&v| v > 0)
}

/// Parses stdout/stderr from `java -version` or `java -XshowSettings:properties -version`.
pub fn parse_java_version_output(output: &str) -> Option<ParsedJavaVersion> {
    let mut full_version: Option<String> = None;
    let mut arch: Option<TargetArch> = None;
    let mut vendor: Option<String> = None;

    for raw_line in output.lines() {
        let line = raw_line.trim();
        let lower = line.to_ascii_lowercase();

        // `java -XshowSettings:properties -version` properties lines.
        if let Some(val) = line.strip_prefix("java.version =") {
            let v = val.trim().to_string();
            if !v.is_empty() {
                full_version = Some(v);
            }
            continue;
        }
        if let Some(val) = line.strip_prefix("os.arch =") {
            arch = parse_arch_token(val.trim());
            continue;
        }
        if let Some(val) = line.strip_prefix("java.vendor =") {
            let v = val.trim().to_string();
            if !v.is_empty() {
                vendor = Some(v);
            }
            continue;
        }

        // Standard `java -version` header line, e.g.:
        // `openjdk version "25.0.1" 2025-10-21 LTS`
        // `java version "1.8.0_412"`
        if full_version.is_none() && lower.contains("version \"") {
            if let Some(start) = line.find('"') {
                let after = &line[start + 1..];
                if let Some(end) = after.find('"') {
                    let candidate = &after[..end];
                    if parse_java_major_from_version_str(candidate).is_some() {
                        full_version = Some(candidate.to_string());
                    }
                }
            }
        }

        if arch.is_none() {
            if lower.contains("aarch64") || lower.contains("arm64") {
                arch = Some(TargetArch::Arm64);
            } else if lower.contains("x86_64") || lower.contains("amd64") || lower.contains("x64") {
                arch = Some(TargetArch::X86_64);
            }
        }

        if vendor.is_none() {
            if lower.contains("temurin") || lower.contains("adoptium") {
                vendor = Some("Eclipse Adoptium".to_string());
            } else if lower.contains("zulu") {
                vendor = Some("Azul Zulu".to_string());
            } else if lower.contains("microsoft") {
                vendor = Some("Microsoft".to_string());
            } else if lower.contains("graalvm") {
                vendor = Some("GraalVM".to_string());
            } else if lower.contains("corretto") {
                vendor = Some("Amazon Corretto".to_string());
            } else if lower.contains("openjdk") {
                vendor = Some("OpenJDK".to_string());
            } else if lower.contains("java(tm)") || lower.contains("oracle") {
                vendor = Some("Oracle".to_string());
            }
        }
    }

    let full_version = full_version?;
    let major_version = parse_java_major_from_version_str(&full_version)?;

    Some(ParsedJavaVersion {
        major_version,
        full_version,
        arch,
        vendor: vendor.unwrap_or_else(|| "Unknown".to_string()),
    })
}

fn parse_arch_token(token: &str) -> Option<TargetArch> {
    match token.trim().to_ascii_lowercase().as_str() {
        "aarch64" | "arm64" => Some(TargetArch::Arm64),
        "x86_64" | "amd64" | "x64" | "x86" | "i386" | "i686" => Some(TargetArch::X86_64),
        _ => None,
    }
}

/// Probes a single Java executable by running `java -XshowSettings:properties -version`.
pub async fn probe_java_binary(
    java_path: &Path,
    managed_by_dmc: bool,
) -> DmcResult<JavaRuntimeInfo> {
    if !java_path.is_file() {
        return Err(DmcError::not_found(format!(
            "Java executable not found: {}",
            java_path.display()
        )));
    }

    let output = tokio::time::timeout(
        Duration::from_secs(5),
        Command::new(java_path)
            .args(["-XshowSettings:properties", "-version"])
            .output(),
    )
    .await
    .map_err(|_| {
        DmcError::internal(format!(
            "timed out probing Java executable: {}",
            java_path.display()
        ))
    })?
    .map_err(|err| {
        DmcError::internal(format!(
            "failed to execute Java binary {}: {err}",
            java_path.display()
        ))
    })?;

    let mut combined = String::from_utf8_lossy(&output.stderr).into_owned();
    if !output.stdout.is_empty() {
        combined.push('\n');
        combined.push_str(&String::from_utf8_lossy(&output.stdout));
    }

    let parsed = parse_java_version_output(&combined).ok_or_else(|| {
        DmcError::invalid_params(format!(
            "unable to parse Java version output from {}",
            java_path.display()
        ))
    })?;

    let arch = parsed.arch.unwrap_or_else(|| HostPlatform::current().arch);
    let canonical = std::fs::canonicalize(java_path).unwrap_or_else(|_| java_path.to_path_buf());

    Ok(JavaRuntimeInfo {
        path: canonical,
        major_version: parsed.major_version,
        full_version: parsed.full_version,
        arch,
        vendor: parsed.vendor,
        managed_by_dmc,
    })
}

/// Collects candidate Java executable paths from managed pool, environment, and OS standard locations.
pub fn discover_java_candidates(data_root: Option<&Path>) -> Vec<(PathBuf, bool)> {
    let exe_name = HostOs::current().java_executable_name();
    let mut results: Vec<(PathBuf, bool)> = Vec::new();
    let mut seen: BTreeSet<PathBuf> = BTreeSet::new();

    let mut push_candidate = |path: PathBuf, managed: bool| {
        if !path.is_file() {
            return;
        }
        let key = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        if seen.insert(key.clone()) {
            results.push((key, managed));
        }
    };

    // 1. DMC-managed runtimes pool (`<DataRoot>/pool/runtimes/`).
    if let Some(root) = data_root {
        let runtimes_dir = root.join("pool").join("runtimes");
        for found in find_java_binaries_under(&runtimes_dir, exe_name, 5) {
            push_candidate(found, true);
        }
    }

    // 2. JAVA_HOME.
    if let Ok(java_home) = std::env::var("JAVA_HOME") {
        let home = PathBuf::from(java_home);
        push_candidate(home.join("bin").join(exe_name), false);
    }

    // 3. PATH.
    if let Ok(path_env) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_env) {
            push_candidate(dir.join(exe_name), false);
        }
    }

    // 4. OS-specific standard JVM install roots.
    #[cfg(target_os = "macos")]
    {
        let mut roots = vec![
            PathBuf::from("/Library/Java/JavaVirtualMachines"),
            PathBuf::from("/opt/homebrew/opt"),
            PathBuf::from("/usr/local/opt"),
        ];
        if let Some(home) = std::env::var_os("HOME") {
            roots.push(PathBuf::from(home).join("Library/Java/JavaVirtualMachines"));
        }
        for root in roots {
            for found in find_java_binaries_under(&root, exe_name, 4) {
                push_candidate(found, false);
            }
        }
    }

    #[cfg(target_os = "windows")]
    {
        let roots = [
            PathBuf::from(r"C:\Program Files\Java"),
            PathBuf::from(r"C:\Program Files\Eclipse Adoptium"),
            PathBuf::from(r"C:\Program Files\Microsoft"),
            PathBuf::from(r"C:\Program Files\Zulu"),
        ];
        for root in roots {
            for found in find_java_binaries_under(&root, exe_name, 3) {
                push_candidate(found, false);
            }
        }
    }

    #[cfg(target_os = "linux")]
    {
        let roots = [PathBuf::from("/usr/lib/jvm"), PathBuf::from("/usr/java")];
        for root in roots {
            for found in find_java_binaries_under(&root, exe_name, 3) {
                push_candidate(found, false);
            }
        }
    }

    results
}

fn find_java_binaries_under(dir: &Path, exe_name: &str, max_depth: usize) -> Vec<PathBuf> {
    let mut found = Vec::new();
    collect_java_recursive(dir, exe_name, 0, max_depth, &mut found);
    found
}

fn collect_java_recursive(
    dir: &Path,
    exe_name: &str,
    depth: usize,
    max_depth: usize,
    out: &mut Vec<PathBuf>,
) {
    if depth > max_depth || !dir.is_dir() {
        return;
    }

    let direct_bin = dir.join("bin").join(exe_name);
    if direct_bin.is_file() {
        out.push(direct_bin);
        return;
    }

    let mac_bundle_bin = dir.join("Contents").join("Home").join("bin").join(exe_name);
    if mac_bundle_bin.is_file() {
        out.push(mac_bundle_bin);
        return;
    }

    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };

    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_java_recursive(&path, exe_name, depth + 1, max_depth, out);
        }
    }
}

/// Scans all local and managed Java runtimes and returns valid `JavaRuntimeInfo` items.
pub async fn scan_local_javas(data_root: Option<&Path>) -> Vec<JavaRuntimeInfo> {
    let candidates = discover_java_candidates(data_root);
    let mut runtimes = Vec::new();

    for (path, managed) in candidates {
        if let Ok(info) = probe_java_binary(&path, managed).await {
            runtimes.push(info);
        }
    }

    runtimes.sort_by(|a, b| {
        b.managed_by_dmc
            .cmp(&a.managed_by_dmc)
            .then_with(|| b.major_version.cmp(&a.major_version))
            .then_with(|| a.path.cmp(&b.path))
    });
    runtimes
}
