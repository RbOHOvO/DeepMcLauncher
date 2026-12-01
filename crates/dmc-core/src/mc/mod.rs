//! Minecraft 核心运行模块（官方版本清单、共享公共池自检、模组加载器与脱管 JVM 启动器）。
//!
//! 严格与 AI 解耦（INV-01），覆盖从拉取清单、校验资源池、生成加载器补丁到启动/监护游戏进程的全链路。
//!
//! ## 子模块导览
//! - [`manifest`] 与 [`rules`]：Mojang 官方版本清单模型、跨平台 `rules` 求值与安全 Maven 坐标映射
//! - [`pool`]：`<DataRoot>/pool/` 共享只读池路径定位与启动前快速/并发文件完整性校验
//! - [`loaders`]：一加载器一文件（`vanilla` / `fabric` / `neoforge` / `forge` / `quilt`）
//! - [`launcher`]：跨平台 JVM 命令行拼装（`command`）、50ms 批脱敏日志流（`log_stream`）与进程生命周期管理
//! - [`saves`]：存档列表、ZIP 备份与还原，以及实例子目录定位

/// 物理隔离副本的创建、试跑标记与合并。
pub mod clones;
/// 外部 `.minecraft` 目录扫描与迁移（PCL2 / HMCL / 官方启动器）。
pub mod external_import;
/// 启动命令、进程生命周期和日志。
pub mod launcher;
/// 各模组加载器的安装与配置。
pub mod loaders;
/// macOS 旧版 JNA 原生崩溃自动兼容补丁。
pub mod macos_jna;
/// 官方版本清单与库坐标。
pub mod manifest;
/// 本地整合包解析与安全解包（Modrinth / CurseForge / MCBBS / MultiMC）。
pub mod modpack;
/// 共享公共池与文件完整性检查。
pub mod pool;
/// 版本清单的运行规则求值。
pub mod rules;
/// 实例快捷目录与存档管理。
pub mod saves;

#[cfg(test)]
mod manifest_pool_tests;

/// 副本应用审批绑定的文件预期。
pub use clones::ExpectedCloneApplyEntry;
/// 游戏进程和启动脚本的统一入口。
pub use launcher::{
    build_launch_command, build_launch_command_with_natives_dir,
    cleanup_isolated_natives_dir_async, compute_auto_memory_mb, export_launch_script,
    query_proc_start_time_ns, supports_modern_quick_play, write_launch_script_file,
    LaunchBuildInput, LaunchCommandSpec, LogRedactorFn, NoopRunLifecycleHook, ProcessLauncher,
    RunLifecycleHook, ScriptPlatform,
};
/// 加载器实现与版本匹配函数。
pub use loaders::{
    candidate_installer_rel_paths, fetch_official_installer_spec, filter_neoforge_versions,
    forge_matches_mc_version, neoforge_matches_mc_version, parse_forge_promotions_versions,
    parse_maven_metadata_versions, record_verified_installer_sha256,
    verify_and_record_installer_archive, verify_and_record_installer_archive_sync,
    verify_cached_installer_offline, verify_installer_archive, verify_installer_archive_sync,
    FabricLoader, ForgeLoader, NeoForgeLoader, QuiltLoader, ResolvedLoaderPatch, VanillaLoader,
    VerifiedInstallerSpec, FABRIC_MAVEN_BASE_URL, FABRIC_META_BASE_URL, FORGE_MAVEN_BASE_URL,
    FORGE_PROMOTIONS_URL, NEOFORGE_MAVEN_BASE_URL, QUILT_MAVEN_BASE_URL, QUILT_META_BASE_URL,
};
/// 版本清单模型与解析辅助。
pub use manifest::{
    evaluate_rules, maven_coord_to_rel_path, ArgumentSpec, ArgumentValue, ArtifactDownload,
    AssetIndexJson, AssetIndexRef, AssetObject, JavaVersionSpec, LatestVersions, LibraryDownloads,
    ManifestRule, OsRuleSpec, RuleContext, VersionArguments, VersionDownloads, VersionJson,
    VersionLibrary, VersionManifestEntry, VersionManifestV2, MOJANG_LIBRARIES_BASE_URL,
    MOJANG_RESOURCES_BASE_URL, MOJANG_VERSION_MANIFEST_V2_URL,
};
/// 共享公共池和完整性检查。
pub use pool::{compute_file_sha1, verify_file_integrity, SharedPool};
/// 存档操作和快捷目录类型。
pub use saves::{
    backup_save, delete_save, list_saves, resolve_instance_subdir, restore_save,
    InstanceSubdirKind, SaveBackupRecord, SaveRestoreOutcome, SaveSummary,
};
