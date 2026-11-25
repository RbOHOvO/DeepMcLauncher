//! Java 运行时与游戏进程追踪类型（Java runtime & active process tracking types）。
//!
//! 覆盖元数据驱动 Java 匹配计划（含 Apple Silicon ARM64 与 Rosetta x86_64 兜底）、
//! SQLite `active_runs` 脱管进程记录以及启动请求与返回句柄。

use std::path::PathBuf;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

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
