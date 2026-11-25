//! 本机与 `<DataRoot>/pool/runtimes/` 公共池 64 位 Java 并发扫描、Homebrew 关键词预滤及版本解析。
//! 磁盘遍历走 `spawn_blocking`，探测限流 4 并发 + 5 秒超时 + `.kill_on_drop(true)`，自动丢弃 32 位 JVM。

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

/// 兼容运行时探测模块的宿主平台入口。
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

/// 从 `java -version` / `-XshowSettings:properties` 解析出的主版本、完整版本、64 位架构与发行商。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedJavaVersion {
    /// 解析得到的 Java 主版本。
    pub major_version: u32,
    /// 完整的 Java 版本字符串。
    pub full_version: String,
    /// 探测到的 JVM 架构。
    pub arch: Option<TargetArch>,
    /// Java 运行时厂商。
    pub vendor: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ArchClassification {
    Supported(TargetArch),
    Unsupported32Bit,
    Unknown,
}

/// 从 Java 版本字符串提取主版本号（兼容旧式 `"1.8.0_412"` 与 JEP 223/322 `"17.0.12"`、`"25.0.1"`）。
pub fn parse_java_major_from_version_str(version: &str) -> Option<u32> {
    let trimmed = version.trim().trim_matches('"');
    if trimmed.is_empty() {
        return None;
    }

    // Java 8 及更早采用 `1.x` 编号（例如 `"1.8.0_412"` -> `8`）。
    if let Some(rest) = trimmed.strip_prefix("1.") {
        let minor_part = rest.split(['.', '_', '-', '+']).next()?;
        return minor_part.parse::<u32>().ok().filter(|&v| v > 0);
    }

    // Java 9+ 采用现代 JEP 223/322 主版本前缀（例如 `"21.0.5"`、`"25-ea"`、`"29.0.1"`）。
    let major_part = trimmed.split(['.', '_', '-', '+']).next()?;
    major_part.parse::<u32>().ok().filter(|&v| v > 0)
}

/// 解析 `java -version` / `-XshowSettings:properties` 输出：显式丢弃 32 位 JVM 防大内存崩溃，
/// 并优先识别具体发行商（如 `Temurin`/`Zulu`）而非首行笼统的 `OpenJDK`。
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

/// 探测单个 Java 可执行文件（5 秒超时 + `.kill_on_drop(true)` 防僵尸进程，Windows 附 `CREATE_NO_WINDOW` 防黑框闪现）。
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
    if !output.status.success() {
        return Err(DmcError::invalid_params("Java 版本探测进程未成功退出。"));
    }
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

/// 按优先级收集候选 Java 可执行路径：`pool/runtimes` 公共池 -> `JAVA_HOME` -> `PATH` -> 系统标准安装目录。
///
/// 返回 `(规范化路径, 是否由 DMC 托管)` 并按真实路径去重，避免软链导致重复探测同一份 JVM。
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
        // 仅深入名称含 Java 关键词的 Homebrew 目录，避免遍历数百个无关 CLI 公式拖慢启动。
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

/// 异步扫描本机与公共池所有 64 位 Java（`spawn_blocking` 遍历 + 4 并发探测），按「托管优先 -> 版本降序」稳定排序。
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
