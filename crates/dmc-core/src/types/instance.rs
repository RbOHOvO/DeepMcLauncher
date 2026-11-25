//! 单源真值实例配置类型（Single-source-of-truth `instance.toml` types）。
//!
//! 后端统一保持 `instance` 语义（前端中文展示为「版本」），包含游戏加载器、运行参数、
//! 专属账号覆写、启动钩子、游玩统计与单调递增修改版本号 `mutation_rev`。

use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::error::{DmcError, DmcResult};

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

impl HooksSpec {
    /// Returns `true` when neither `pre_launch` nor `post_exit` contains any non-whitespace script.
    pub fn is_empty(&self) -> bool {
        self.pre_launch.trim().is_empty() && self.post_exit.trim().is_empty()
    }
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
    #[serde(default = "super::default_schema_version")]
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
    pub const CURRENT_SCHEMA_VERSION: u32 = 1;

    pub fn new(
        id: impl Into<String>,
        name: impl Into<String>,
        created_at: impl Into<String>,
        game: GameSpec,
    ) -> Self {
        Self {
            schema_version: super::default_schema_version(),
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

    /// Validates `schema_version` bounds before reading or persisting `instance.toml`.
    pub fn validate(&self) -> DmcResult<()> {
        if self.schema_version == 0 || self.schema_version > Self::CURRENT_SCHEMA_VERSION {
            return Err(DmcError::invalid_params(format!(
                "Unsupported instance.toml schema_version {} (supported: 1..={})",
                self.schema_version,
                Self::CURRENT_SCHEMA_VERSION,
            )));
        }
        Ok(())
    }
}
