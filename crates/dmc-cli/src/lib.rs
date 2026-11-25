//! 本机 API 服务与 CLI 客户端的共用入口，供桌面宿主和集成测试复用。

/// 带回环端点发现的在线与离线客户端。
pub mod client;
/// 桌面进程内嵌的回环 HTTP 与 SSE 服务。
pub mod local_api;
/// 把命令行快捷语法转换为核心指令。
pub mod shortcuts;
