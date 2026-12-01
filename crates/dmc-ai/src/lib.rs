//! DeepMinecraft 内置 AI 工作台（`dmc-ai`）。
//!
//! Copyright (C) 2026 RbOH_OvO. Licensed under GPL-3.0-only with Section 7
//! Additional Terms (see `LICENSE` and `ADDITIONAL_TERMS.md`).
//!
//! 严格单向依赖 `dmc-core`（守住 INV-01 / INV-02），提供只追加 JSONL 日记、
//! `BTreeMap` 冻结核心工具表、权限模式（标准审批/规划只读/自动写入）、
//! 闭合边界压缩、历史分叉与连续修订撤回。

mod blocking;
mod bound_io;
mod file_identity;
mod http_read;
mod image_store;
mod memory_store;
/// Player-configurable Minecraft turn workflows.
pub mod presets;
mod sse_lines;

/// 闭合边界压缩与任务熔断。
pub mod compaction;
/// 会话 JSONL 事件与追加写入。
pub mod diary;
/// 会话恢复、合成结账与历史分叉。
pub mod diary_resume;
/// OpenAI 兼容模型请求与流式客户端。
pub mod llm;
/// 流式响应、思考标签及工具调用解析。
pub mod llm_sse;
/// AI 插件中心（MCP 服务器与 Skills 技能）。
pub mod plugins;
/// 三段提示与思考回放策略。
pub mod prompt;
/// 冻结核心工具表与参数定义。
pub mod tools;
/// 连续修订段撤回与文件指纹复核。
pub mod undo;

/// 工作台交互卡片及反馈接口。
pub mod cards;
/// 桌面端 `ai.*` 指令实现。
mod desktop_ai_ops;
/// 桌面端 Tauri 进程内桥接门面与不可伪造审批中心。
pub mod desktop_bridge;
/// 桌面端 `ai.*` 指令参数 Schema 与全量指令契约聚合。
pub mod desktop_schema;
mod profile_credentials;
/// 只追加会话与流式智能体运行循环。
pub mod runtime;
/// 目标隔离的工具批次调度。
pub mod scheduler;
mod stream_events;

/// 桌面端总控门面、审批/反馈中心与全量 Schema 导出。
pub use desktop_bridge::{
    DesktopAiFeedbackEvent, DesktopApprovalHub, DesktopBridge, DesktopFeedbackHub,
    DesktopL3ApprovalEvent, TOPIC_AI_FEEDBACK_REQUESTED, TOPIC_DESKTOP_L3_APPROVAL_REQUESTED,
};
/// 桌面端 AI 指令契约导出。
pub use desktop_schema::{export_ai_command_schemas, export_desktop_command_schemas};
/// AI 交互卡片的玩家决议。
pub use diary::FeedbackDecision;
/// 对齐 DeepSeek V4 / DSH 的推理深度档位。
pub use prompt::ReasoningEffort;
/// 内置 AI 工作台门面与运行模式。
pub use runtime::{AiWorkbench, HarnessMode};
/// 统一流式事件及其判别类型。
pub use stream_events::{AiStreamDelta, AiStreamDeltaEvent};

#[cfg(test)]
mod tests;
