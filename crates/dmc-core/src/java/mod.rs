//! Metadata-driven Java discovery, version matching (up to Java 25 & Apple Silicon Rosetta 2),
//! and Mojang/Adoptium runtime installation.

pub mod installer;
pub mod matcher;
pub mod probe;

pub use installer::{
    adoptium_assets_api_url, adoptium_binary_url, extract_verified_runtime_archive,
    install_java_archive_from_url, install_mojang_runtime_manifest, mojang_platform_key,
    plan_target_dir, runtime_install_dir, AdoptiumAssetEntry, ArchiveFormat, MojangRuntimeCatalog,
    MojangRuntimeFileManifest, MOJANG_JAVA_RUNTIMES_URL,
};
pub use matcher::{
    ensure_rosetta_ready, is_apple_silicon_native_mc, parse_mc_version_tuple, plan_java_runtime,
    select_target_arch, JavaMatchRequest,
};
pub use probe::{
    detect_rosetta_status, discover_java_candidates, parse_java_major_from_version_str,
    parse_java_version_output, probe_java_binary, scan_local_javas, HostOs, HostPlatform,
    ParsedJavaVersion, RosettaStatus, ROSETTA_INSTALL_CMD,
};
