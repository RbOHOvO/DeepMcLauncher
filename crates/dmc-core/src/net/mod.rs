//! HTTP client with proxy/DoH support, multi-mirror downloader (Mojang + BMCLAPI),
//! SHA1/SHA256 verification, 100ms progress batching, and hot mirror cancellation.
//!
//! Owned by the M1 networking & download track (`crates/dmc-core/src/net/`).

pub mod client;
pub mod downloader;
pub mod mirrors;

pub use client::{
    normalize_polite_user_agent, redact_url_userinfo, sanitize_reqwest_error, BandwidthLimiter,
    DohConfig, NetClient, ProxyCredentials, DEFAULT_CONNECT_TIMEOUT, DEFAULT_DOH_JSON_ENDPOINT,
    DEFAULT_REQUEST_TIMEOUT, DEFAULT_USER_AGENT_PREFIX,
};
pub use downloader::{
    part_path_for, verify_file_hash, DownloaderConfig, MultiSourceDownloader,
    DEFAULT_CHUNK_IDLE_TIMEOUT, DEFAULT_PROGRESS_INTERVAL,
};
pub use mirrors::{
    ActiveMirrorSnapshot, BmclapiMirror, MirrorRegistry, MojangOfficialMirror,
    DEFAULT_BMCLAPI_429_BASE_BACKOFF, DEFAULT_BMCLAPI_BASE_URL, MAX_429_BACKOFF,
};
