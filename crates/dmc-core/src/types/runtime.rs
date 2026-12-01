//! Java 运行时与游戏进程追踪类型（Java runtime & active process tracking types）。
//!
//! 覆盖元数据驱动 Java 匹配计划（含 Apple Silicon ARM64 与 Rosetta x86_64 兜底）、
//! SQLite `active_runs` 脱管进程记录以及启动请求与返回句柄。

use std::path::PathBuf;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Java 运行时目标 CPU 架构（覆盖 Apple Silicon 原生 `Arm64` 与老版本 Rosetta 2 `X86_64`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TargetArch {
    Arm64,
    X86_64,
}

/// 已扫描到的本机或 DeepMinecraft 托管 Java 运行时信息。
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

/// Java 自动安装规划器选定的官方/社区下载源。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum JavaInstallSource {
    MojangRuntime,
    AdoptiumTemurin,
}

/// 元数据驱动的 Java 版本匹配与自动下载规划结果（覆盖至 MC 26.1 / Java 25）。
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

/// SQLite `active_runs` 记录的游戏进程生命周期状态（`STARTING` | `RUNNING` | `EXITED`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum RunState {
    Starting,
    Running,
    Exited,
}

/// SQLite `active_runs` 单行模型：用 `pid` + `proc_start_time_ns` 守护存活脱管游戏进程防误写，
/// 并记录退出码与受控停机标记供隔离副本试跑验真。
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
    /// 子进程退出码（正常退出通常为 `Some(0)`，被信号终止或未落盘为 `None`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// 是否由用户或 AI 通过 `mc.stop` 主动优雅停机（区分受控关窗与自发崩溃）。
    #[serde(default)]
    pub stopped_by_user: bool,
}

/// 启动正式实例或隔离测试副本的请求入参。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LaunchRequest {
    pub instance_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clone_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id_override: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quick_play_server: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quick_play_singleplayer: Option<String>,
    #[serde(default)]
    pub force_multi_launch: bool,
}

/// 拉起脱管 Minecraft JVM 后立即返回的运行句柄（含 `run_id`、`pid` 与脱敏日志路径）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LaunchHandle {
    pub run_id: String,
    pub instance_id: String,
    pub pid: u32,
    pub log_file: PathBuf,
    pub started_at: i64,
}
