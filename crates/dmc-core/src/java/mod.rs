//! 元数据驱动 Java 运行时管理模块（探测、Java 8..25+ 动态匹配、Apple Silicon Rosetta 2 与双源安装）。
//! Metadata-driven Java discovery, version/arch matching, and Mojang/Adoptium runtime installation.
//!
//! ## 模块导览 / Submodules
//! - [`platform`]: 宿主机系统/芯片识别与 Rosetta 2 状态探测
//! - [`probe`]: 本机与公共池 Java 扫描及 `java -version` 输出解析
//! - [`matcher`]: 按 MC 版本清单动态规划目标 Java 版本与芯片架构
//! - [`archive`]: 运行时压缩包防 Zip-Slip 安全解压、`.staging` 原子切换与 Unix `+x` 赋权
//! - [`catalog`] & [`installer`]: Mojang 官方运行时清单与 Adoptium Temurin 流式/并发下载落盘

pub mod archive;
pub mod catalog;
pub mod installer;
pub mod matcher;
pub mod platform;
pub mod probe;

#[cfg(test)]
mod tests;

pub use archive::{extract_verified_runtime_archive, ArchiveFormat};
pub use installer::{
    adoptium_assets_api_url, adoptium_binary_url, install_java_archive_from_url,
    install_mojang_runtime_manifest, mojang_platform_key, plan_target_dir, runtime_install_dir,
    AdoptiumAssetEntry, AdoptiumBinaryInfo, AdoptiumPackageInfo, MojangRuntimeCatalog,
    MojangRuntimeEntry, MojangRuntimeFileDownloads, MojangRuntimeFileEntry,
    MojangRuntimeFileManifest, MojangRuntimeManifestRef, MojangRuntimeVersionInfo,
    MOJANG_JAVA_RUNTIMES_URL,
};
pub use matcher::{
    compare_java_version_strings, ensure_rosetta_ready, is_apple_silicon_native_mc,
    parse_mc_version_tuple, plan_java_runtime, select_target_arch, JavaMatchRequest,
};
pub use platform::{
    detect_rosetta_status, HostOs, HostPlatform, RosettaStatus, ROSETTA_INSTALL_CMD,
};
pub use probe::{
    discover_java_candidates, parse_java_major_from_version_str, parse_java_version_output,
    probe_java_binary, scan_local_javas, ParsedJavaVersion,
};
