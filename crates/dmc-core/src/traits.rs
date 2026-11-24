use async_trait::async_trait;
use tokio_util::sync::CancellationToken;

use crate::error::DmcResult;
use crate::types::{
    AccountKind, AccountRecord, AssetKind, LaunchAuthTokens, LoaderInstallRequest, LoaderKind,
    LoaderProfilePatch, LoaderVersion, ParsedJarMeta,
};

/// 1. Download mirror strategy (Mojang official / BMCLAPI).
#[async_trait]
pub trait DownloadMirror: Send + Sync {
    fn id(&self) -> &'static str;
    fn display_name(&self) -> &'static str;
    fn priority(&self) -> i32;

    fn is_official(&self) -> bool {
        false
    }

    fn max_concurrency(&self) -> usize {
        16
    }

    /// Rewrites an official logical URL to this mirror, or returns `None` if unsupported.
    fn rewrite_url(&self, original_url: &str, kind: AssetKind) -> Option<String>;
}

/// 2. Authentication provider strategy (Offline / Microsoft / Yggdrasil).
#[async_trait]
pub trait AuthProvider: Send + Sync {
    fn kind(&self) -> AccountKind;

    /// Refreshes credentials if needed and returns launch-ready authentication tokens.
    async fn refresh_or_prepare_launch(
        &self,
        account: &AccountRecord,
        cancel: CancellationToken,
    ) -> DmcResult<LaunchAuthTokens>;
}

/// 3. Mod loader installer strategy (Vanilla / Fabric / NeoForge / Forge / Quilt).
#[async_trait]
pub trait ModLoader: Send + Sync {
    fn kind(&self) -> LoaderKind;

    async fn list_versions(
        &self,
        mc_version: &str,
        cancel: CancellationToken,
    ) -> DmcResult<Vec<LoaderVersion>>;

    async fn install_profile(
        &self,
        req: &LoaderInstallRequest,
        cancel: CancellationToken,
    ) -> DmcResult<LoaderProfilePatch>;
}

/// Read-only ZIP directory index passed into `JarMetaParser` (never extracts full archives).
pub trait ReadOnlyZipIndex: Send + Sync {
    fn contains_entry(&self, entry_path: &str) -> bool;
    fn read_entry_bytes(&self, entry_path: &str, max_bytes: usize) -> DmcResult<Vec<u8>>;
    fn collect_top_level_packages(&self) -> Vec<String>;
}

/// 4. Loader-specific JAR metadata parser (implemented in M2 for Fabric/Quilt/NeoForge/Forge).
#[async_trait]
pub trait JarMetaParser: Send + Sync {
    fn loader_kind(&self) -> LoaderKind;
    fn can_parse(&self, zip: &dyn ReadOnlyZipIndex) -> bool;
    fn parse(&self, zip: &dyn ReadOnlyZipIndex) -> DmcResult<ParsedJarMeta>;
}
