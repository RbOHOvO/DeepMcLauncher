//! 本机与 `<DataRoot>/pool/runtimes/` 公共池 Java 并发扫描、Homebrew 预滤及 64 位版本解析。
//! Concurrent local/managed Java binary discovery, Homebrew pre-filtering, and 64-bit version parsing.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use futures_util::stream::{self, StreamExt};
use tokio::process::Command;

use crate::error::{DmcError, DmcResult};
use crate::java::archive::collect_java_binaries_under;
use crate::java::matcher::compare_java_version_strings;
use crate::types::{JavaRuntimeInfo, TargetArch};

pub use super::platform::{
    detect_rosetta_status, HostOs, HostPlatform, RosettaStatus, ROSETTA_INSTALL_CMD,
};

const PROBE_CONCURRENCY: usize = 4;

#[cfg(target_os = "macos")]
const HOMEBREW_JAVA_KEYWORDS: &[&str] = &[
    "openjdk",
    "java",
    "jdk",
    "jre",
    "temurin",
    "adoptium",
    "zulu",
    "graalvm",
    "corretto",
    "liberica",
    "dragonwell",
    "jbr",
    "sapmachine",
];

/// Parsed fields from `java -version` or `java -XshowSettings:properties -version`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedJavaVersion {
    pub major_version: u32,
    pub full_version: String,
    pub arch: Option<TargetArch>,
    pub vendor: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ArchClassification {
    Supported(TargetArch),
    Unsupported32Bit,
    Unknown,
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
///
/// Rejects 32-bit JVMs (`x86`/`i386`/`i686`/`arm`/`32-Bit VM`) so they are never misidentified as
/// 64-bit runtimes, and prioritizes specific distribution vendors (`Temurin`, `Zulu`, etc.) over
/// generic first-line `openjdk` headers.
pub fn parse_java_version_output(output: &str) -> Option<ParsedJavaVersion> {
    let mut full_version: Option<String> = None;
    let mut arch: Option<TargetArch> = None;
    let mut saw_32bit = false;
    let mut prop_vendor: Option<String> = None;
    let mut specific_vendor: Option<&'static str> = None;
    let mut generic_openjdk = false;

    for raw_line in output.lines() {
        let line = raw_line.trim();
        let lower = line.to_ascii_lowercase();

        if let Some(val) = line.strip_prefix("java.version =") {
            let v = val.trim().to_string();
            if !v.is_empty() {
                full_version = Some(v);
            }
            continue;
        }
        if let Some(val) = line.strip_prefix("os.arch =") {
            match classify_arch_token(val.trim()) {
                ArchClassification::Supported(a) => arch = Some(a),
                ArchClassification::Unsupported32Bit => saw_32bit = true,
                ArchClassification::Unknown => {}
            }
            continue;
        }
        if let Some(val) = line.strip_prefix("sun.arch.data.model =") {
            if val.trim() == "32" {
                saw_32bit = true;
            }
            continue;
        }
        if let Some(val) = line.strip_prefix("java.vendor =") {
            let v = val.trim().to_string();
            if !v.is_empty() {
                prop_vendor = Some(v);
            }
            continue;
        }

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

        if lower.contains("32-bit") {
            saw_32bit = true;
        }
        if arch.is_none() {
            if lower.contains("aarch64") || lower.contains("arm64") {
                arch = Some(TargetArch::Arm64);
            } else if lower.contains("x86_64") || lower.contains("amd64") || lower.contains("x64") {
                arch = Some(TargetArch::X86_64);
            }
        }

        if specific_vendor.is_none() {
            specific_vendor = detect_specific_vendor(&lower);
        }
        if lower.contains("openjdk") {
            generic_openjdk = true;
        }
    }

    if saw_32bit {
        return None;
    }

    let full_version = full_version?;
    let major_version = parse_java_major_from_version_str(&full_version)?;

    let vendor = match prop_vendor {
        Some(v) if !v.eq_ignore_ascii_case("openjdk") && !v.eq_ignore_ascii_case("n/a") => v,
        _ => specific_vendor
            .map(str::to_string)
            .or_else(|| generic_openjdk.then(|| "OpenJDK".to_string()))
            .or(prop_vendor)
            .unwrap_or_else(|| "Unknown".to_string()),
    };

    Some(ParsedJavaVersion {
        major_version,
        full_version,
        arch,
        vendor,
    })
}

fn detect_specific_vendor(lower: &str) -> Option<&'static str> {
    if lower.contains("temurin") || lower.contains("adoptium") {
        Some("Eclipse Adoptium")
    } else if lower.contains("zulu") || lower.contains("azul") {
        Some("Azul Zulu")
    } else if lower.contains("liberica") || lower.contains("bellsoft") {
        Some("BellSoft Liberica")
    } else if lower.contains("microsoft") {
        Some("Microsoft")
    } else if lower.contains("graalvm") {
        Some("GraalVM")
    } else if lower.contains("corretto") {
        Some("Amazon Corretto")
    } else if lower.contains("jetbrains") {
        Some("JetBrains")
    } else if lower.contains("dragonwell") {
        Some("Alibaba Dragonwell")
    } else if lower.contains("sapmachine") {
        Some("SAP SapMachine")
    } else if lower.contains("java(tm)") || lower.contains("oracle") {
        Some("Oracle")
    } else {
        None
    }
}

fn classify_arch_token(token: &str) -> ArchClassification {
    match token.trim().to_ascii_lowercase().as_str() {
        "aarch64" | "arm64" => ArchClassification::Supported(TargetArch::Arm64),
        "x86_64" | "amd64" | "x64" => ArchClassification::Supported(TargetArch::X86_64),
        "x86" | "i386" | "i486" | "i586" | "i686" | "x86_32" | "arm" | "armv7" | "armv7l"
        | "ppc" => ArchClassification::Unsupported32Bit,
        _ => ArchClassification::Unknown,
    }
}

/// Probes a single Java executable by running `java -XshowSettings:properties -version`
/// with `.kill_on_drop(true)` and Windows `CREATE_NO_WINDOW`.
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

    let mut cmd = Command::new(java_path);
    cmd.args(["-XshowSettings:properties", "-version"])
        .stdin(Stdio::null())
        .kill_on_drop(true);

    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let output = tokio::time::timeout(Duration::from_secs(5), cmd.output())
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
            "unsupported or unparseable Java version output from {}",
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
        for found in collect_java_binaries_under(&runtimes_dir, exe_name, 5, false) {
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
        let mut jvm_roots = vec![PathBuf::from("/Library/Java/JavaVirtualMachines")];
        if let Some(home) = std::env::var_os("HOME") {
            jvm_roots.push(PathBuf::from(home).join("Library/Java/JavaVirtualMachines"));
        }
        for root in jvm_roots {
            for found in collect_java_binaries_under(&root, exe_name, 4, false) {
                push_candidate(found, false);
            }
        }
        for brew_opt in [Path::new("/opt/homebrew/opt"), Path::new("/usr/local/opt")] {
            if let Ok(entries) = std::fs::read_dir(brew_opt) {
                for entry in entries.flatten() {
                    let name_lower = entry.file_name().to_string_lossy().to_ascii_lowercase();
                    if HOMEBREW_JAVA_KEYWORDS
                        .iter()
                        .any(|kw| name_lower.contains(kw))
                    {
                        for found in collect_java_binaries_under(&entry.path(), exe_name, 3, false)
                        {
                            push_candidate(found, false);
                        }
                    }
                }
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
            PathBuf::from(r"C:\Program Files\BellSoft"),
        ];
        for root in roots {
            for found in collect_java_binaries_under(&root, exe_name, 3, false) {
                push_candidate(found, false);
            }
        }
    }

    #[cfg(target_os = "linux")]
    {
        let roots = [PathBuf::from("/usr/lib/jvm"), PathBuf::from("/usr/java")];
        for root in roots {
            for found in collect_java_binaries_under(&root, exe_name, 3, false) {
                push_candidate(found, false);
            }
        }
    }

    results
}

/// Scans all local and managed Java runtimes off the async thread (`spawn_blocking` discovery +
/// `buffer_unordered(4)` concurrent probes) and returns deterministically sorted runtimes.
pub async fn scan_local_javas(data_root: Option<&Path>) -> Vec<JavaRuntimeInfo> {
    let root_owned = data_root.map(Path::to_path_buf);
    let candidates =
        tokio::task::spawn_blocking(move || discover_java_candidates(root_owned.as_deref()))
            .await
            .unwrap_or_default();

    let mut runtimes: Vec<JavaRuntimeInfo> = stream::iter(candidates)
        .map(|(path, managed)| async move { probe_java_binary(&path, managed).await.ok() })
        .buffer_unordered(PROBE_CONCURRENCY)
        .filter_map(|opt| async move { opt })
        .collect()
        .await;

    runtimes.sort_by(|a, b| {
        b.managed_by_dmc
            .cmp(&a.managed_by_dmc)
            .then_with(|| b.major_version.cmp(&a.major_version))
            .then_with(|| compare_java_version_strings(&b.full_version, &a.full_version))
            .then_with(|| a.path.cmp(&b.path))
    });
    runtimes
}
