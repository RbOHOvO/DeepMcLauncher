//! 三级风控、沙盒访问模式与统一命令信封类型（Risk, sandbox & command protocol types）。
//!
//! 跨 Tauri `invoke`、本机轻量 HTTP API 与 `dmc` CLI 共享，并使用 `BTreeMap`
//! 导出确定性 Schema 字典以保障前缀缓存与序列化字节稳定。

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::error::DmcError;

/// Dynamic 3-tier security risk classification (`Safe` = L1, `Confirm` = L2, `Critical` = L3).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum RiskLevel {
    Safe,
    Confirm,
    Critical,
}

/// Path sandbox access tier distinguishing player workspace files from protected core metadata.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SandboxAccessMode {
    /// Player content only (blocks `instance.toml`, `.dmc/pending_op.json`, `.dmc/snapshots`, `.dmc/sessions`).
    PlayerContent,
    /// Core internal storage operations permitted to manage instance metadata and snapshots.
    CoreInternal,
}

/// Unified command invocation request shared across Tauri invoke, local HTTP API, and CLI.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CallRequest {
    pub command: String,
    #[serde(default)]
    pub params: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirm_token: Option<String>,
}

/// Unified command invocation response envelope.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CallResponse {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<DmcError>,
}

impl CallResponse {
    pub fn success(result: serde_json::Value) -> Self {
        Self {
            ok: true,
            result: Some(result),
            error: None,
        }
    }

    pub fn failure(error: DmcError) -> Self {
        Self {
            ok: false,
            result: None,
            error: Some(error),
        }
    }
}

/// Deterministic schema export map keyed by command id (`BTreeMap` preserves byte stability).
pub type CommandSchemaMap = BTreeMap<String, serde_json::Value>;
