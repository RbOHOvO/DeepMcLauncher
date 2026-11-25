//! Minecraft 核心运行模块（版本清单、公共池自检、加载器安装与脱管 JVM 启动器）。
//! Minecraft version manifests, shared pool integrity, mod loaders, and detached JVM launcher.
//!
//! ## 模块导览 / Submodules
//! - [`manifest`] & [`rules`]: Mojang 官方版本清单模型、跨平台 `rules` 求值与 Maven 坐标映射
//! - [`pool`]: `<DataRoot>/pool/` 共享只读池路径定位与启动前快速文件完整性校验
//! - [`loaders`]: 一加载器一文件（`vanilla` / `fabric` / `neoforge`；M2 平铺扩展 `forge` / `quilt`）
//! - [`launcher`]: 跨平台 JVM 命令行拼装 (`command`)、50ms 批脱敏日志流 (`log_stream`) 与进程生命周期

pub mod launcher;
pub mod loaders;
pub mod manifest;
pub mod pool;
pub mod rules;

#[cfg(test)]
mod manifest_pool_tests;

pub use launcher::{
    build_launch_command, compute_auto_memory_mb, query_proc_start_time_ns,
    supports_modern_quick_play, LaunchBuildInput, LaunchCommandSpec, LogRedactorFn,
    NoopRunLifecycleHook, ProcessLauncher, RunLifecycleHook,
};
pub use loaders::{
    neoforge_matches_mc_version, parse_maven_metadata_versions, FabricLoader, NeoForgeLoader,
    VanillaLoader, FABRIC_MAVEN_BASE_URL, FABRIC_META_BASE_URL, NEOFORGE_MAVEN_BASE_URL,
};
pub use manifest::{
    evaluate_rules, maven_coord_to_rel_path, ArgumentSpec, ArgumentValue, ArtifactDownload,
    AssetIndexJson, AssetIndexRef, AssetObject, JavaVersionSpec, LatestVersions, LibraryDownloads,
    ManifestRule, OsRuleSpec, RuleContext, VersionArguments, VersionDownloads, VersionJson,
    VersionLibrary, VersionManifestEntry, VersionManifestV2, MOJANG_LIBRARIES_BASE_URL,
    MOJANG_RESOURCES_BASE_URL, MOJANG_VERSION_MANIFEST_V2_URL,
};
pub use pool::{compute_file_sha1, verify_file_integrity, SharedPool};
