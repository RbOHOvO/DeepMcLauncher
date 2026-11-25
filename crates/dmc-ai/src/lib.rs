//! DeepMinecraft 内置 AI 创作与排错工作台（`dmc-ai`，M3 里程碑交付）。
//!
//! 严格单向依赖 `dmc-core`（守住 INV-01 / INV-02），不污染纯核心启动器包；
//! M3 将在此落地只追加 JSONL 日记本、`BTreeMap` 冻结工具表、`ReasoningReplayPolicy`、
//! `artifact.read` 大产物分页回读、闭合边界压缩与 60 轮软熔断。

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
/// 三段提示与思考回放策略。
pub mod prompt;
/// 冻结核心工具表与参数定义。
pub mod tools;
/// 连续修订段撤回与文件指纹复核。
pub mod undo;

/// 工作台交互卡片及反馈接口。
pub mod cards;
/// 只追加会话与流式智能体运行循环。
pub mod runtime;
/// 目标隔离的工具批次调度。
pub mod scheduler;

/// 内置 AI 工作台门面。
pub use runtime::AiWorkbench;

#[cfg(test)]
mod tests;
