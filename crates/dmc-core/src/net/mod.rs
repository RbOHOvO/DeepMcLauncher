//! 网络传输与多源高速下载引擎（`dmc_core::net`）。
//!
//! 本模块统一承接启动器所有对外 HTTP 请求（游戏资源下载、登录鉴权预检、Java 安装包拉取），核心设计守住三条底线：
//! - **防卡死与热切换**：支持运行时热更新代理、`User-Agent`、并发度与镜像源开关，关闭 BMCLAPI 立即中断在途连接切回官方源（`INV-08`）；
//! - **断点续传与防损坏**：下载落盘先写 `.part` 临时文件，严格校验 HTTP `206 Content-Range` 与 `SHA-1`/`SHA-256` 后再原子改名；
//! - **零凭据泄露**：代理口令（含密码内嵌 `@` 的复杂场景）在所有报错与日志出口统一遮蔽为 `<REDACTED:proxy_auth>`（`INV-04`）。
//!
//! 子模块导览：
//! - `client`：支持写盘前预构建、写盘后无失败热替换的统一 `NetClient`；
//! - `proxy`：HTTP/SOCKS5 代理组装、礼貌 `User-Agent` 规范化与多 URL 账密脱敏；
//! - `doh`：可选 JSON DNS-over-HTTPS 解析缓存、`bypass_host` 代理绕过与系统 DNS 兜底；
//! - `limiter`：带纪元号 `epoch` 与 `Drop` 自动退账守卫的异步 GCRA 全局带宽限速器；
//! - `mirrors`：Mojang 官方源与 BMCLAPI 路由重写及独立 `CancellationToken` 注册表；
//! - `downloader`：多源并发故障转移、64 KiB 流式哈希校验与 100ms 节流进度聚合。

/// 可热更新的统一网络客户端。
pub mod client;
/// 可选的 DNS-over-HTTPS 解析器。
pub mod doh;
/// 多源并发下载器。
pub mod downloader;
/// 全局带宽限制器。
pub mod limiter;
/// 下载镜像配置和切换。
pub mod mirrors;
/// 代理配置和网络诊断脱敏。
pub mod proxy;

#[cfg(test)]
mod tests;

/// 客户端与默认网络超时。
pub use client::{
    NetClient, PreparedNetworkRebuild, DEFAULT_CONNECT_TIMEOUT, DEFAULT_REQUEST_TIMEOUT,
};
/// DNS-over-HTTPS 配置与默认端点。
pub use doh::{DohConfig, DEFAULT_DOH_JSON_ENDPOINT};
/// 下载接口、校验及节流参数。
pub use downloader::{
    part_path_for, verify_file_hash, DownloaderConfig, MultiSourceDownloader,
    DEFAULT_CHUNK_IDLE_TIMEOUT, DEFAULT_PROGRESS_INTERVAL,
};
/// 共享带宽限制器。
pub use limiter::BandwidthLimiter;
/// 官方镜像和 BMCLAPI 镜像接口及参数。
pub use mirrors::{
    ActiveMirrorSnapshot, BmclapiMirror, MirrorRegistry, MojangOfficialMirror,
    DEFAULT_BMCLAPI_429_BASE_BACKOFF, DEFAULT_BMCLAPI_BASE_URL, MAX_429_BACKOFF,
};
/// 代理认证和 URL 脱敏接口。
pub use proxy::{
    normalize_polite_user_agent, redact_url_for_diagnostics, redact_url_userinfo,
    sanitize_reqwest_error, ProxyCredentials, DEFAULT_USER_AGENT_PREFIX,
};
