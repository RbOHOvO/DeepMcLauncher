//! Mojang 官方 `java-runtime/all.json` 与 Eclipse Adoptium v3 API 元数据模型及目录规划。
//!
//! 统一定义两大 Java 下载源的 JSON 反序列化结构、平台键名映射及 `<DataRoot>/pool/runtimes/`
//! 公共池落盘目录命名规则，支持任意主版本（Java 8..25+）的动态索引。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::java::platform::HostOs;
use crate::java::probe::parse_java_major_from_version_str;
use crate::types::{JavaInstallPlan, TargetArch};

/// Mojang 官方 Java 运行时总目录（`java-runtime/all.json`）地址。
pub const MOJANG_JAVA_RUNTIMES_URL: &str = "https://launchermeta.mojang.com/v1/products/java-runtime/2ec0cc96c44e5a76b9c8b7c39df7210883d12871/all.json";

/// 将 `(HostOs, TargetArch)` 映射为 Mojang `java-runtime/all.json` 顶层的平台键名。
pub const fn mojang_platform_key(os: HostOs, arch: TargetArch) -> &'static str {
    match (os, arch) {
        (HostOs::MacOs, TargetArch::Arm64) => "mac-os-arm64",
        (HostOs::MacOs, TargetArch::X86_64) => "mac-os",
        (HostOs::Windows, TargetArch::X86_64) => "windows-x64",
        (HostOs::Windows, TargetArch::Arm64) => "windows-arm64",
        (HostOs::Linux, TargetArch::X86_64) => "linux",
        (HostOs::Linux, TargetArch::Arm64) => "linux-arm64",
    }
}

/// 构造 Adoptium Temurin v3 最新 GA JRE 的直接下载链接（动态兼容 Java 8..25+）。
pub fn adoptium_binary_url(major: u32, os: HostOs, arch: TargetArch) -> String {
    let arch_str = match arch {
        TargetArch::Arm64 => "aarch64",
        TargetArch::X86_64 => "x64",
    };
    format!(
        "https://api.adoptium.net/v3/binary/latest/{major}/ga/{}/{arch_str}/jre/hotspot/normal/eclipse?project=jdk",
        os.adoptium_os_name()
    )
}

/// 构造 Adoptium Temurin v3 元数据查询链接，用于获取真实压缩包地址与 SHA-256 校验值。
pub fn adoptium_assets_api_url(major: u32, os: HostOs, arch: TargetArch) -> String {
    let arch_str = match arch {
        TargetArch::Arm64 => "aarch64",
        TargetArch::X86_64 => "x64",
    };
    format!(
        "https://api.adoptium.net/v3/assets/latest/{major}/hotspot?os={}&architecture={arch_str}&image_type=jre",
        os.adoptium_os_name()
    )
}

/// 计算受管 Java 运行时在共享池中的规范安装目录：`<DataRoot>/pool/runtimes/<component>-<arch>/`。
pub fn runtime_install_dir(data_root: &Path, component: &str, arch: TargetArch) -> PathBuf {
    let arch_slug = match arch {
        TargetArch::Arm64 => "arm64",
        TargetArch::X86_64 => "x86_64",
    };
    // 清理来自远端清单的组件名，仅保留安全文件名字符，防止构造出越界目录名。
    let clean_component: String = component
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    data_root
        .join("pool")
        .join("runtimes")
        .join(format!("{clean_component}-{arch_slug}"))
}

/// 按 `JavaInstallPlan` 推导对应的公共池目标安装目录（无组件名时回退 `java-<major>`）。
pub fn plan_target_dir(data_root: &Path, plan: &JavaInstallPlan) -> PathBuf {
    let component = plan
        .component_name
        .clone()
        .unwrap_or_else(|| format!("java-{}", plan.required_major));
    runtime_install_dir(data_root, &component, plan.target_arch)
}

/// Mojang `java-runtime/all.json` 顶层目录：`平台键 -> 组件名 -> 运行时条目列表`。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MojangRuntimeCatalog(pub BTreeMap<String, BTreeMap<String, Vec<MojangRuntimeEntry>>>);

/// Mojang 运行时目录中的单个组件条目（含分文件清单索引与版本信息）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MojangRuntimeEntry {
    pub manifest: MojangRuntimeManifestRef,
    pub version: MojangRuntimeVersionInfo,
}

/// Mojang 运行时清单或单个原始文件的下载索引（SHA-1、字节大小与下载 URL）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MojangRuntimeManifestRef {
    pub sha1: String,
    pub size: u64,
    pub url: String,
}

/// Mojang 运行时组件的版本描述信息。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MojangRuntimeVersionInfo {
    pub name: String,
    #[serde(default)]
    pub released: Option<String>,
}

/// 单个 Mojang Java 运行时的逐文件展开清单，描述需创建的目录、文件与相对软链。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MojangRuntimeFileManifest {
    pub files: BTreeMap<String, MojangRuntimeFileEntry>,
}

/// Mojang 逐文件运行时清单中的单个条目（`directory` / `file` / `link`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MojangRuntimeFileEntry {
    #[serde(rename = "type")]
    pub entry_type: String,
    #[serde(default)]
    pub executable: bool,
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default)]
    pub downloads: Option<MojangRuntimeFileDownloads>,
}

/// Mojang 逐文件条目的下载地址容器（当前读取未压缩的 `raw` 原始文件）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MojangRuntimeFileDownloads {
    pub raw: MojangRuntimeManifestRef,
}

/// Adoptium `/v3/assets/latest/{major}/hotspot` 响应中的单条发行包记录（所需子集）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdoptiumAssetEntry {
    pub binary: AdoptiumBinaryInfo,
}

/// Adoptium 发行包中的二进制载荷描述。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdoptiumBinaryInfo {
    pub package: AdoptiumPackageInfo,
}

/// Adoptium 压缩包下载信息（直链、文件名、SHA-256 校验和与字节数）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdoptiumPackageInfo {
    pub link: String,
    pub name: String,
    pub checksum: String,
    pub size: u64,
}

impl MojangRuntimeCatalog {
    /// 按 `(os, arch)` 与组件名查找 Mojang 运行时条目。
    ///
    /// 若精确组件名未命中（如未来新组件命名变更），则自动回退扫描同平台下所有组件，
    /// 匹配首个 `version.name` 主版本号等于 `required_major` 的条目，保证元数据驱动前向兼容。
    pub fn resolve_entry(
        &self,
        os: HostOs,
        arch: TargetArch,
        component: Option<&str>,
        required_major: u32,
    ) -> Option<(&str, &MojangRuntimeEntry)> {
        let platform_map = self.0.get(mojang_platform_key(os, arch))?;

        if let Some(comp) = component {
            if let Some((comp_key, entries)) = platform_map.get_key_value(comp) {
                if let Some(entry) = entries.first() {
                    return Some((comp_key.as_str(), entry));
                }
            }
        }

        // 兜底按主版本号动态匹配，避免 Mojang 新增 `java-runtime-epsilon` 等组件名时失效。
        for (comp_name, entries) in platform_map {
            if let Some(entry) = entries.first() {
                if parse_java_major_from_version_str(&entry.version.name) == Some(required_major) {
                    return Some((comp_name.as_str(), entry));
                }
            }
        }
        None
    }
}
