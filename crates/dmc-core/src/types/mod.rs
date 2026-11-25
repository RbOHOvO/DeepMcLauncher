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
