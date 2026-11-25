//! 多源下载任务、哈希校验与进度回报类型（Download & integrity types）。
//!
//! 供 `net` 模块与各安装器共用，涵盖镜像路由资产分类、SHA-1/SHA-256 校验规范、
//! 单文件下载指令以及批量下载实时进度与完成报告。

use std::path::PathBuf;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Download asset classification for mirror routing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AssetKind {
    Manifest,
    ClientJar,
    Library,
    Asset,
    Runtime,
    Mod,
    LoaderMeta,
    Tool,
}

/// Expected cryptographic integrity digest for a downloaded artifact.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "algo", content = "hex", rename_all = "lowercase")]
pub enum HashSpec {
    Sha1(String),
    Sha256(String),
}

/// Single file download instruction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DownloadItem {
    pub url: String,
    pub asset_kind: AssetKind,
    pub dest_path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hash: Option<HashSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_size: Option<u64>,
    #[serde(default = "super::default_true")]
    pub allow_mirrors: bool,
}

/// Live progress snapshot for a batch download.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DownloadProgress {
    pub task_id: String,
    pub completed_bytes: u64,
    pub total_bytes: u64,
    pub speed_bytes_per_sec: u64,
    pub completed_files: usize,
    pub total_files: usize,
}

/// Completion summary for a batch download.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DownloadReport {
    pub task_id: String,
    pub completed_files: usize,
    pub skipped_existing: usize,
    pub total_bytes: u64,
    pub elapsed_ms: u64,
    pub fallback_to_official_count: usize,
}
