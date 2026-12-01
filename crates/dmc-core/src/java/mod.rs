//! 元数据驱动的 Java 运行时管理模块（本机探测、动态匹配至 Java 25+、Apple Silicon Rosetta 2 兜底与双源安装）。
//!
//! 遵循 INV-08：不写死 Java 8/17/21 上限，一切以 Minecraft 版本清单的 `javaVersion` 元数据为准。
//!
//! ## 子模块导览
//! - [`platform`]：宿主机系统/CPU 架构识别与 Apple Silicon Rosetta 2 状态探测
//! - [`probe`]：本机与 `<DataRoot>/pool/runtimes/` 公共池并发扫描及 64 位版本解析
//! - [`matcher`]：按 MC 版本清单动态规划目标 Java 主版本与芯片架构（含 `MC <= 1.18.2` Rosetta 2 规则）
//! - [`archive`]：运行时压缩包防 Zip-Slip / 防两跳软链逃逸安全解压、`.staging` 原子切换与 Unix `+x` 赋权
//! - [`catalog`] 与 [`installer`]：Mojang 官方运行时清单与 Adoptium Temurin 流式/并发下载落盘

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
    detect_rosetta_status, host_total_memory_mib, HostOs, HostPlatform, RosettaStatus,
    ROSETTA_INSTALL_CMD,
};
pub use probe::{
    discover_java_candidates, parse_java_major_from_version_str, parse_java_version_output,
    probe_java_binary, scan_local_javas, ParsedJavaVersion,
};
