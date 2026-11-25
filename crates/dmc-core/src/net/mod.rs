//! 网络传输与多源高速下载引擎（`dmc_core::net`）。
//! Networking & multi-mirror high-speed download engine (`dmc_core::net`).
//!
//! 模块导航 / Module layout:
//! - [`client`]: 统一 `reqwest` HTTP 客户端与超时封装 / Unified HTTP client.
//! - [`proxy`]: 代理配置、礼貌 `User-Agent` 与含 `@` 代理口令脱敏 / Proxy & URL redaction.
//! - [`doh`]: 可选 JSON DoH 解析缓存与一键切回系统 DNS / Optional JSON DoH resolver.
//! - [`limiter`]: 异步无锁快路径 GCRA 全局带宽限速器 / Lock-free GCRA global bandwidth limiter.
//! - [`mirrors`]: 官方源 + BMCLAPI 路由重写与独立令牌注册表 / Mirror strategies & registry.
//! - [`downloader`]: 多源并发下载、`.part` 206 续传、哈希强校验与 100ms 进度聚合 / Downloader.

pub mod client;
pub mod doh;
pub mod downloader;
pub mod limiter;
pub mod mirrors;
pub mod proxy;

#[cfg(test)]
mod tests;

pub use client::{
    NetClient, PreparedNetworkRebuild, DEFAULT_CONNECT_TIMEOUT, DEFAULT_REQUEST_TIMEOUT,
};
pub use doh::{DohConfig, DEFAULT_DOH_JSON_ENDPOINT};
pub use downloader::{
    part_path_for, verify_file_hash, DownloaderConfig, MultiSourceDownloader,
    DEFAULT_CHUNK_IDLE_TIMEOUT, DEFAULT_PROGRESS_INTERVAL,
};
pub use limiter::BandwidthLimiter;
pub use mirrors::{
    ActiveMirrorSnapshot, BmclapiMirror, MirrorRegistry, MojangOfficialMirror,
    DEFAULT_BMCLAPI_429_BASE_BACKOFF, DEFAULT_BMCLAPI_BASE_URL, MAX_429_BACKOFF,
};
pub use proxy::{
    normalize_polite_user_agent, redact_url_userinfo, sanitize_reqwest_error, ProxyCredentials,
    DEFAULT_USER_AGENT_PREFIX,
};
