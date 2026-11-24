//! Minecraft version manifests, shared pool integrity checking, M1 mod loaders
//! (Vanilla / Fabric / NeoForge), and detached JVM launching with 50ms redacted log batching.

pub mod launcher;
pub mod loaders;
pub mod manifest;
pub mod pool;

pub use launcher::{
    build_launch_command, compute_auto_memory_mb, supports_modern_quick_play, LaunchBuildInput,
    LaunchCommandSpec, LogRedactorFn, NoopRunLifecycleHook, ProcessLauncher, RunLifecycleHook,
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
