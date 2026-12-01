//! DeepMinecraft 纯核心启动器引擎（`dmc-core`）。
//!
//! Copyright (C) 2026 RbOH_OvO. Licensed under GPL-3.0-only with Section 7
//! Additional Terms (see `LICENSE` and `ADDITIONAL_TERMS.md`).
//!
//! 严格遵守 INV-01 红线：本 Crate **零 AI 依赖**，编译期保证不配置任何 API Key 时
//! 100% 传统启动器能力（存储、安全脱敏、双源下载、三类登录、Java 匹配与 MC 启动）均可独立编译运行。
//! 后端统一保持 `instance` 语义，前端中文界面展示为「版本」。

pub mod app;
pub mod auth;
pub mod commands;
pub mod content;
pub mod error;
pub mod events;
pub mod java;
pub mod mc;
pub mod net;
pub mod security;
pub mod storage;
pub mod traits;
pub mod types;

pub use app::AppCore;
pub use commands::{
    export_command_schemas, is_forbidden_http_command, CommandDispatcher, DispatchChannel,
    L3ApprovalHandler, L3ApprovalRequest, L3Decision,
};
pub use error::{DmcError, DmcResult, ErrorCode};
pub use events::{
    AppCapabilitiesEvent, DmcEventEnvelope, EventBus, LaunchStage, McLaunchStageEvent, McLogBatch,
    McProcessStateEvent, TaskProgressBatch, TaskProgressItem, UiSlotItem, TAURI_EVENT_NAME,
    TOPIC_AI_STREAM_DELTA, TOPIC_APP_CAPABILITIES, TOPIC_CONFIG_CHANGED, TOPIC_INVENTORY_CHANGED,
    TOPIC_MC_LAUNCH_STAGE, TOPIC_MC_LOG_BATCH, TOPIC_MC_PROCESS_STATE, TOPIC_TASK_PROGRESS_BATCH,
};
pub use java::host_total_memory_mib;
pub use traits::{AuthProvider, DownloadMirror, JarMetaParser, ModLoader, ReadOnlyZipIndex};
pub use types::*;

#[cfg(test)]
#[path = "lib_tests.rs"]
mod tests;
