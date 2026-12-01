//! 核心共享数据结构总入口（Core shared data types）。
//!
//! 按业务领域拆分为全局配置、单源实例、账号凭据、运行时进程、下载、协议与加载器/体检 7 个子模块，
//! 并在此统一重导出，保持 `dmc_core::types::*` 与 `dmc_core::*` 对外公开 API 100% 稳定。

pub mod auth;
pub mod config;
pub mod download;
pub mod instance;
pub mod loader_content;
pub mod protocol;
pub mod runtime;

pub use auth::{AccountKind, AccountRecord, LaunchAuthTokens};
pub use config::{
    AiProfileMeta, AppConfig, MirrorEntry, MirrorSettings, NetworkSettings, ProxyKind,
    ReasoningReplayPolicy, RedactedSecret, UiSettings,
};
pub use download::{AssetKind, DownloadItem, DownloadProgress, DownloadReport, HashSpec};
pub use instance::{
    GameSpec, HooksSpec, InstanceAccountSpec, InstanceConfig, InstanceStats, JavaMode,
    LauncherBehavior, LoaderKind, MemoryMode, RuntimeSpec,
};
pub use loader_content::{
    LoaderInstallRequest, LoaderLibrary, LoaderProfilePatch, LoaderVersion, ParsedJarMeta,
    ParsedModDependency, ParsedModInfo,
};
pub use protocol::{CallRequest, CallResponse, CommandSchemaMap, RiskLevel, SandboxAccessMode};
pub use runtime::{
    ActiveRunRecord, JavaInstallPlan, JavaInstallSource, JavaRuntimeInfo, LaunchHandle,
    LaunchRequest, RunState, TargetArch,
};

const fn default_schema_version() -> u32 {
    1
}

const fn default_true() -> bool {
    true
}

/// 校验启动器自更新源地址：仅允许 HTTPS 或本机回环 HTTP（`localhost`/`127.0.0.1`/`::1`），禁止夹带账密。
pub fn validate_update_feed_url(raw: &str) -> crate::error::DmcResult<url::Url> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(crate::error::DmcError::invalid_params(
            "更新源地址格式无效。",
        ));
    }
    let parsed = url::Url::parse(trimmed)
        .map_err(|_| crate::error::DmcError::invalid_params("更新源地址格式无效。"))?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(crate::error::DmcError::invalid_params(
            "更新源地址不得包含明文账号密码。",
        ));
    }
    let is_loopback = parsed
        .host_str()
        .is_some_and(|h| matches!(h, "localhost" | "127.0.0.1" | "::1" | "[::1]"));
    if parsed.scheme() != "https" && !(parsed.scheme() == "http" && is_loopback) {
        return Err(crate::error::DmcError::invalid_params(
            "更新源地址仅允许 HTTPS 或本机回环 HTTP 地址。",
        ));
    }
    Ok(parsed)
}
