//! 三级风控、沙盒访问模式与统一命令信封类型（Risk, sandbox & command protocol types）。
//!
//! 跨 Tauri `invoke`、本机轻量 HTTP API 与 `dmc` CLI 共享，并使用 `BTreeMap`
//! 导出确定性 Schema 字典以保障前缀缓存与序列化字节稳定。

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::error::DmcError;

/// 动态三级安全风险分级（`Safe` = L1 直放行、`Confirm` = L2 二次确认、`Critical` = L3 桌面 60 秒红框）。
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum RiskLevel {
    Safe,
    Confirm,
    Critical,
}

/// 路径沙盒访问权限层级，区分普通玩家工作区文件与受核心独占保护的内部元数据。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SandboxAccessMode {
    /// 仅限玩家内容目录（禁止修改 `instance.toml`、`.dmc/pending_op.json`、`.dmc/snapshots`、`.dmc/sessions`）。
    PlayerContent,
    /// 核心内部存储操作专用层级，允许维护实例配置真值、快照与恢复标记。
    CoreInternal,
}

/// 跨 Tauri `invoke`、本机 HTTP API 与 `dmc` CLI 共享的统一命令调用请求信封。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CallRequest {
    pub command: String,
    #[serde(default)]
    pub params: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirm_token: Option<String>,
}

/// 统一命令调用响应信封（成功携带 `result`，失败携带结构化 `DmcError`）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CallResponse {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<DmcError>,
}

impl CallResponse {
    /// 构造成功响应信封。
    pub fn success(result: serde_json::Value) -> Self {
        Self {
            ok: true,
            result: Some(result),
            error: None,
        }
    }

    /// 构造失败响应信封。
    pub fn failure(error: DmcError) -> Self {
        Self {
            ok: false,
            result: None,
            error: Some(error),
        }
    }
}

/// 按命令 ID 字典序排列的确定性 JSON Schema 导出表（`BTreeMap` 守住序列化字节稳定）。
pub type CommandSchemaMap = BTreeMap<String, serde_json::Value>;
