use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, ZeroizeOnDrop};

use crate::error::DmcError;

/// Wrapper for in-memory secret strings that zeroizes on drop and never prints plaintext.
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct RedactedSecret(String);

impl RedactedSecret {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn expose_secret(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for RedactedSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<REDACTED:secret>")
    }
}

impl fmt::Display for RedactedSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<REDACTED:secret>")
    }
}

/// Supported Minecraft mod loaders (M1: Vanilla/Fabric/NeoForge; M2: Forge/Quilt).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum LoaderKind {
    Vanilla,
    Fabric,
    NeoForge,
    Forge,
    Quilt,
}

impl fmt::Display for LoaderKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let label = match self {
            Self::Vanilla => "vanilla",
            Self::Fabric => "fabric",
            Self::NeoForge => "neoforge",
            Self::Forge => "forge",
            Self::Quilt => "quilt",
        };
        f.write_str(label)
    }
}

/// Supported Minecraft account authentication kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum AccountKind {
    Offline,
    Microsoft,
    Yggdrasil,
}

/// Account metadata persisted in `config.toml` (secrets live exclusively in `credentials.enc`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AccountRecord {
    pub id: String,
    pub kind: AccountKind,
    pub username: String,
    pub uuid: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub yggdrasil_api_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cred_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skin_url: Option<String>,
    pub updated_at: String,
}

/// Ephemeral launch authentication tokens kept in memory only for JVM startup.
/// Zeroized on drop; `Debug` strictly redacts `access_token`.
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct LaunchAuthTokens {
    pub username: String,
    pub uuid: String,
    pub access_token: String,
    pub user_type: String,
    pub extra_jvm_args: Vec<String>,
}

impl fmt::Debug for LaunchAuthTokens {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LaunchAuthTokens")
            .field("username", &self.username)
            .field("uuid", &self.uuid)
            .field("access_token", &"<REDACTED:mc_token>")
            .field("user_type", &self.user_type)
            .field("extra_jvm_args_count", &self.extra_jvm_args.len())
            .finish()
    }
}

/// Single download mirror entry in `config.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MirrorEntry {
    pub enabled: bool,
    pub priority: i32,
}

/// Download mirror configuration (Mojang official + BMCLAPI).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MirrorSettings {
    pub bmclapi: MirrorEntry,
    pub mojang: MirrorEntry,
    #[serde(default)]
    pub priority_order: Vec<String>,
}

impl Default for MirrorSettings {
    fn default() -> Self {
        Self {
            bmclapi: MirrorEntry {
                enabled: true,
                priority: 100,
            },
            mojang: MirrorEntry {
                enabled: true,
                priority: 10,
            },
            priority_order: vec!["bmclapi".to_string(), "mojang".to_string()],
        }
    }
}

/// Network proxy mode.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ProxyKind {
    #[default]
    Direct,
    System,
    Http,
    Socks5,
}

/// Network and download transport settings stored in `config.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NetworkSettings {
    #[serde(default)]
    pub doh_enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doh_url: Option<String>,
    #[serde(default)]
    pub proxy_kind: ProxyKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_port: Option<u16>,
    /// Reference key in `credentials.enc` for proxy username/password; never store plaintext here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_cred_key: Option<String>,
    #[serde(default = "default_max_concurrency")]
    pub max_concurrency: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed_limit_bytes_per_sec: Option<u64>,
    #[serde(default = "default_user_agent")]
    pub user_agent: String,
}

const fn default_max_concurrency() -> usize {
    16
}

fn default_user_agent() -> String {
    format!("DeepMinecraft/{}", env!("CARGO_PKG_VERSION"))
}

impl Default for NetworkSettings {
    fn default() -> Self {
        Self {
            doh_enabled: false,
            doh_url: None,
            proxy_kind: ProxyKind::Direct,
            proxy_host: None,
            proxy_port: None,
            proxy_cred_key: None,
            max_concurrency: default_max_concurrency(),
            speed_limit_bytes_per_sec: None,
            user_agent: default_user_agent(),
        }
    }
}

/// Per-model reasoning replay strategy metadata (used by `dmc-ai` in M3).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningReplayPolicy {
    #[default]
    Auto,
    PreserveAcrossTurnsWithTools,
    CurrentUserTurnOnly,
    Omit,
}

/// Non-secret AI model profile metadata stored in `config.toml` (API key stored in `credentials.enc`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AiProfileMeta {
    pub id: String,
    pub name: String,
    pub base_url: String,
    pub model_id: String,
    pub cred_key: String,
    #[serde(default = "default_ai_role")]
    pub role: String,
    #[serde(default = "default_context_window")]
    pub context_window: u32,
    #[serde(default)]
    pub reasoning_replay_policy: ReasoningReplayPolicy,
    #[serde(default)]
    pub is_active: bool,
}

fn default_ai_role() -> String {
    "primary".to_string()
}

const fn default_context_window() -> u32 {
    65_536
}

/// UI preferences persisted in `config.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UiSettings {
    #[serde(default = "default_theme")]
    pub theme: String,
    #[serde(default = "default_accent")]
    pub accent: String,
    #[serde(default = "default_true")]
    pub fun_kaomoji: bool,
    #[serde(default = "default_true")]
    pub paper_grain: bool,
    #[serde(default)]
    pub reduce_motion: bool,
}

fn default_theme() -> String {
    "light".to_string()
}

fn default_accent() -> String {
    "cobalt".to_string()
}

const fn default_true() -> bool {
    true
}

impl Default for UiSettings {
    fn default() -> Self {
        Self {
            theme: default_theme(),
            accent: default_accent(),
            fun_kaomoji: true,
            paper_grain: true,
            reduce_motion: false,
        }
    }
}

/// Global application configuration persisted in `<AppDir>/config.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AppConfig {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_root: Option<PathBuf>,
    #[serde(default)]
    pub mirrors: MirrorSettings,
    #[serde(default)]
    pub network: NetworkSettings,
    #[serde(default)]
    pub accounts: Vec<AccountRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_account_id: Option<String>,
    #[serde(default = "default_true")]
    pub ai_enabled: bool,
    #[serde(default)]
    pub ai_profiles: Vec<AiProfileMeta>,
    #[serde(default)]
    pub ui: UiSettings,
}

const fn default_schema_version() -> u32 {
    1
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            schema_version: default_schema_version(),
            data_root: None,
            mirrors: MirrorSettings::default(),
            network: NetworkSettings::default(),
            accounts: Vec::new(),
            default_account_id: None,
            ai_enabled: true,
            ai_profiles: Vec::new(),
            ui: UiSettings::default(),
        }
    }
}

/// Java selection strategy per instance.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum JavaMode {
    #[default]
    Auto,
    Custom,
}

/// JVM memory allocation mode per instance.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum MemoryMode {
    #[default]
    Auto,
    Fixed,
}

/// Desktop window behavior after launching Minecraft.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum LauncherBehavior {
    Keep,
    #[default]
    Minimize,
    Hide,
}

/// Minecraft version and loader section of `instance.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GameSpec {
    pub mc_version: String,
    pub loader: LoaderKind,
    #[serde(default)]
    pub loader_version: String,
}

/// Runtime and window settings section of `instance.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RuntimeSpec {
    #[serde(default)]
    pub java_mode: JavaMode,
    #[serde(default)]
    pub java_path: String,
    #[serde(default)]
    pub memory_mode: MemoryMode,
    #[serde(default = "default_max_memory_mb")]
    pub max_memory_mb: u32,
    #[serde(default)]
    pub extra_jvm_args: Vec<String>,
    #[serde(default = "default_window_width")]
    pub window_width: u32,
    #[serde(default = "default_window_height")]
    pub window_height: u32,
    #[serde(default)]
    pub fullscreen: bool,
    #[serde(default)]
    pub window_title: String,
    #[serde(default)]
    pub quick_play_server: String,
    #[serde(default)]
    pub launcher_behavior: LauncherBehavior,
}

const fn default_max_memory_mb() -> u32 {
    4096
}

const fn default_window_width() -> u32 {
    1280
}

const fn default_window_height() -> u32 {
    720
}

impl Default for RuntimeSpec {
    fn default() -> Self {
        Self {
            java_mode: JavaMode::Auto,
            java_path: String::new(),
            memory_mode: MemoryMode::Auto,
            max_memory_mb: default_max_memory_mb(),
            extra_jvm_args: Vec::new(),
            window_width: default_window_width(),
            window_height: default_window_height(),
            fullscreen: false,
            window_title: String::new(),
            quick_play_server: String::new(),
            launcher_behavior: LauncherBehavior::Minimize,
        }
    }
}

/// Account override section of `instance.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct InstanceAccountSpec {
    #[serde(default)]
    pub override_account_id: String,
}

/// Lifecycle hooks section of `instance.toml` (Level 2 Confirm on modify; ignored in clones).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HooksSpec {
    #[serde(default)]
    pub pre_launch: String,
    #[serde(default)]
    pub post_exit: String,
}

/// Playtime and last-played statistics section of `instance.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct InstanceStats {
    #[serde(default)]
    pub play_time_sec: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_played_at: Option<String>,
}

/// Single-source-of-truth instance configuration persisted at `<DataRoot>/instances/<id>/instance.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct InstanceConfig {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub group: String,
    #[serde(default)]
    pub starred: bool,
    #[serde(default)]
    pub icon: String,
    #[serde(default)]
    pub mutation_rev: u64,
    pub created_at: String,
    pub game: GameSpec,
    #[serde(default)]
    pub runtime: RuntimeSpec,
    #[serde(default)]
    pub account: InstanceAccountSpec,
    #[serde(default)]
    pub hooks: HooksSpec,
    #[serde(default)]
    pub stats: InstanceStats,
}

impl InstanceConfig {
    pub fn new(
        id: impl Into<String>,
        name: impl Into<String>,
        created_at: impl Into<String>,
        game: GameSpec,
    ) -> Self {
        Self {
            schema_version: default_schema_version(),
            id: id.into(),
            name: name.into(),
            group: String::new(),
            starred: false,
            icon: String::new(),
            mutation_rev: 0,
            created_at: created_at.into(),
            game,
            runtime: RuntimeSpec::default(),
            account: InstanceAccountSpec::default(),
            hooks: HooksSpec::default(),
            stats: InstanceStats::default(),
        }
    }
}

/// CPU architecture for Java runtime selection (supports Apple Silicon ARM64 + Rosetta x86_64).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TargetArch {
    Arm64,
    X86_64,
}

/// Discovered or DMC-managed Java runtime installation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct JavaRuntimeInfo {
    pub path: PathBuf,
    pub major_version: u32,
    pub full_version: String,
    pub arch: TargetArch,
    #[serde(default)]
    pub vendor: String,
    #[serde(default)]
    pub managed_by_dmc: bool,
}

/// Download source selected by Java runtime planner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum JavaInstallSource {
    MojangRuntime,
    AdoptiumTemurin,
}

/// Metadata-driven Java selection and auto-install plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct JavaInstallPlan {
    pub required_major: u32,
    pub target_arch: TargetArch,
    pub requires_rosetta: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub existing_match: Option<JavaRuntimeInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub download_source: Option<JavaInstallSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub component_name: Option<String>,
}

/// Running state recorded in SQLite `active_runs` (`STARTING` | `RUNNING` | `EXITED`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum RunState {
    Starting,
    Running,
    Exited,
}

/// Row model for SQLite `active_runs` protecting active detached Minecraft processes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ActiveRunRecord {
    pub run_id: String,
    pub instance_id: String,
    pub is_clone: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clone_id: Option<String>,
    pub state: RunState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proc_start_time_ns: Option<i64>,
    pub started_at: i64,
    pub updated_at: i64,
}

/// Request payload to launch a Minecraft instance or isolated test clone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LaunchRequest {
    pub instance_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clone_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id_override: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quick_play_server: Option<String>,
    #[serde(default)]
    pub force_multi_launch: bool,
}

/// Returned immediately after spawning a detached Minecraft JVM process.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LaunchHandle {
    pub run_id: String,
    pub instance_id: String,
    pub pid: u32,
    pub log_file: PathBuf,
    pub started_at: i64,
}

/// Download asset classification for mirror routing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AssetKind {
    Manifest,
    ClientJar,
    Library,
    Asset,
    Runtime,
    Mod,
    LoaderMeta,
    Tool,
}

/// Expected cryptographic integrity digest for a downloaded artifact.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "algo", content = "hex", rename_all = "lowercase")]
pub enum HashSpec {
    Sha1(String),
    Sha256(String),
}

/// Single file download instruction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DownloadItem {
    pub url: String,
    pub asset_kind: AssetKind,
    pub dest_path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hash: Option<HashSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_size: Option<u64>,
    #[serde(default = "default_true")]
    pub allow_mirrors: bool,
}

/// Live progress snapshot for a batch download.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DownloadProgress {
    pub task_id: String,
    pub completed_bytes: u64,
    pub total_bytes: u64,
    pub speed_bytes_per_sec: u64,
    pub completed_files: usize,
    pub total_files: usize,
}

/// Completion summary for a batch download.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DownloadReport {
    pub task_id: String,
    pub completed_files: usize,
    pub skipped_existing: usize,
    pub total_bytes: u64,
    pub elapsed_ms: u64,
    pub fallback_to_official_count: usize,
}

/// Dynamic 3-tier security risk classification (`Safe` = L1, `Confirm` = L2, `Critical` = L3).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum RiskLevel {
    Safe,
    Confirm,
    Critical,
}

/// Path sandbox access tier distinguishing player workspace files from protected core metadata.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SandboxAccessMode {
    /// Player content only (blocks `instance.toml`, `.dmc/pending_op.json`, `.dmc/snapshots`, `.dmc/sessions`).
    PlayerContent,
    /// Core internal storage operations permitted to manage instance metadata and snapshots.
    CoreInternal,
}

/// Version metadata entry returned by `ModLoader::list_versions`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LoaderVersion {
    pub version: String,
    pub mc_version: String,
    pub stable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub released_at: Option<String>,
}

/// Input parameters for `ModLoader::install_profile`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LoaderInstallRequest {
    pub mc_version: String,
    pub loader_version: String,
    pub pool_dir: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub java_path: Option<PathBuf>,
}

/// Single classpath library required by a game or loader profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LoaderLibrary {
    pub name: String,
    pub path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha1: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
}

/// Launch profile patch produced by installing a mod loader.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LoaderProfilePatch {
    pub loader: LoaderKind,
    pub loader_version: String,
    pub main_class: String,
    #[serde(default)]
    pub libraries: Vec<LoaderLibrary>,
    #[serde(default)]
    pub extra_jvm_args: Vec<String>,
    #[serde(default)]
    pub extra_game_args: Vec<String>,
    #[serde(default)]
    pub recommended_companion_mods: Vec<String>,
}

/// Parsed dependency edge extracted from a mod JAR descriptor (M2 inspector).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ParsedModDependency {
    pub target_mod_id: String,
    pub kind: String,
    pub version_range: String,
}

/// Single mod entry parsed from a JAR archive (M2 inspector).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ParsedModInfo {
    pub mod_id: String,
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default)]
    pub provides: Vec<String>,
    #[serde(default)]
    pub dependencies: Vec<ParsedModDependency>,
}

/// Metadata parsed from a single JAR layer (M2 3-layer Jar-in-Jar inspector).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ParsedJarMeta {
    pub loader: LoaderKind,
    #[serde(default)]
    pub mods: Vec<ParsedModInfo>,
    #[serde(default)]
    pub nested_jar_paths: Vec<String>,
    #[serde(default)]
    pub top_level_packages: Vec<String>,
}

/// Unified command invocation request shared across Tauri invoke, local HTTP API, and CLI.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CallRequest {
    pub command: String,
    #[serde(default)]
    pub params: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirm_token: Option<String>,
}

/// Unified command invocation response envelope.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CallResponse {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<DmcError>,
}

impl CallResponse {
    pub fn success(result: serde_json::Value) -> Self {
        Self {
            ok: true,
            result: Some(result),
            error: None,
        }
    }

    pub fn failure(error: DmcError) -> Self {
        Self {
            ok: false,
            result: None,
            error: Some(error),
        }
    }
}

/// Deterministic schema export map keyed by command id (`BTreeMap` preserves byte stability).
pub type CommandSchemaMap = BTreeMap<String, serde_json::Value>;
