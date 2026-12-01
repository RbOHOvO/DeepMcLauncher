//! AI 插件中心（MCP 服务器 + Skills 技能）核心数据模型与公开入口。
//!
//! 严守 `INV-01`（零代码侵入 `dmc-core`）与 `INV-04`（MCP 请求头与环境变量密钥只存加密凭据箱，
//! 永不以明文落盘至 `ai_plugins.json` 或返回前端）。

mod bind;
pub(crate) mod credentials;
mod discovery;
mod mcp_client;
mod mcp_proto;
mod mcp_stdio;
mod process_tree;
mod runtime_bind;
pub mod skill_md;
mod snapshot;
mod storage;
#[cfg(test)]
mod tests;
mod transport_credentials;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::diary::SessionScope;

pub(crate) use bind::validate_plaintext_transport;
pub use bind::{
    build_skill_record, mcp_http_canonical_origin, mcp_transport_binding_key, merge_secret_entries,
    resolve_mcp_secrets_for_target, to_safe_mcp_view, validate_mcp_http_url, validate_plugin_id,
    validate_transport,
};
pub use mcp_client::{call_mcp_tool, probe_mcp_server, McpProbeResult};
pub(crate) use runtime_bind::{
    active_skills_for_scope, check_live_mcp_binding, execute_mcp_tool, MCP_REVOKED_MESSAGE,
};
pub use skill_md::{format_skill_md, parse_skill_md, slugify_plugin_id};
#[cfg(test)]
pub(crate) use snapshot::active_mcp_bindings;
pub(crate) use snapshot::freeze_mcp_snapshot;
pub use snapshot::McpToolSnapshot;
pub(crate) use storage::{
    load_mcp_secrets_with_binding, load_mcp_secrets_with_binding_async, load_state,
    load_state_async, metadata_secret_filter, register_secrets_in_redactor, save_state,
    save_state_async, PLUGIN_LOCK,
};

/// MCP 服务器传输协议配置（不含任何明文密钥）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum McpTransport {
    /// Streamable HTTP / HTTP+SSE 远端或本机端点。
    Http {
        /// MCP JSON-RPC 端点地址（仅允许 `http` / `https`，禁止内嵌账密）。
        url: String,
        /// 存储在加密凭据箱中的自定义请求头键名列表。
        #[serde(default)]
        header_keys: Vec<String>,
    },
    /// 本机子进程 Stdio JSON-RPC 传输（直接传参，不经 Shell 拼接）。
    Stdio {
        /// 可执行文件名或路径（如 `npx`、`uvx`、`node`）。
        command: String,
        /// 命令行参数列表。
        #[serde(default)]
        args: Vec<String>,
        /// 存储在加密凭据箱中的环境变量键名列表。
        #[serde(default)]
        env_keys: Vec<String>,
    },
}

/// 通过 MCP `tools/list` 同步得到的工具元数据。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct McpToolSpec {
    /// MCP 服务器声明的原始工具名。
    pub name: String,
    /// 工具说明。
    #[serde(default)]
    pub description: String,
    /// JSON Schema 入参定义。
    #[serde(default = "default_object_schema")]
    pub input_schema: Value,
    /// 该工具是否声明为只读（来自 MCP `annotations.readOnlyHint` 或服务器只读策略）。
    #[serde(default)]
    pub read_only: bool,
}

fn default_object_schema() -> Value {
    json!({ "type": "object", "properties": {} })
}

/// 落盘在 `<AppDir>/ai_plugins.json` 中的单个 MCP 服务器配置（无明文凭据）。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct McpServerRecord {
    /// 服务器唯一标识（小写字母/数字/`-`/`_`）。
    pub id: String,
    /// 界面展示名称。
    pub name: String,
    /// 简短用途说明。
    #[serde(default)]
    pub description: String,
    /// 是否启用（启用且已同步工具的服务器会冻结到新会话工具表中）。
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// 传输配置。
    pub transport: McpTransport,
    /// 是否将该服务器所有工具视为只读（关闭时外部工具默认走确认卡且在 Plan 模式拦截）。
    #[serde(default)]
    pub read_only: bool,
    /// 配置修订号（新建或变更传输/只读/密钥时单调递增，用于同步回写 CAS 与执行期校验）。
    #[serde(default = "default_config_rev")]
    pub config_rev: u64,
    /// Select revision-scoped vault entries; older manifests use the legacy key until edited.
    #[serde(default)]
    pub versioned_credentials: bool,
    /// 最近一次同步 `discovered_tools` 时的配置修订号。
    #[serde(default)]
    pub tools_synced_rev: Option<u64>,
    /// 最近一次同步发现的工具清单。
    #[serde(default)]
    pub discovered_tools: Vec<McpToolSpec>,
    /// The last successful discovery returned a partial catalog.
    #[serde(default)]
    pub tools_truncated: bool,
    /// 最近连通状态（`connected` / `error`）。
    #[serde(default)]
    pub last_status: Option<String>,
    /// 最近一次脱敏后的错误消息。
    #[serde(default)]
    pub last_error: Option<String>,
    /// 最近一次探测时间戳（毫秒）。
    #[serde(default)]
    pub last_tested_at: Option<i64>,
    /// 最后更新时间戳（毫秒）。
    #[serde(default)]
    pub updated_at: i64,
}

/// 返回前端的安全脱敏 MCP 视图（只暴露键名与已存标志，绝不暴露明文请求头或环境变量值）。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct McpServerSafeView {
    /// 唯一标识。
    pub id: String,
    /// 展示名称。
    pub name: String,
    /// 简述。
    pub description: String,
    /// 启停状态。
    pub enabled: bool,
    /// 传输方式及公开参数。
    pub transport: McpTransport,
    /// 是否按只读服务器处理。
    pub read_only: bool,
    /// 已同步的 MCP 工具列表。
    pub discovered_tools: Vec<McpToolSpec>,
    /// The last successful discovery returned a partial catalog.
    #[serde(default)]
    pub tools_truncated: bool,
    /// 最近连通状态。
    pub last_status: Option<String>,
    /// 最近错误信息（已脱敏）。
    pub last_error: Option<String>,
    /// 最近探测时间（毫秒）。
    pub last_tested_at: Option<i64>,
    /// 最后更新时间（毫秒）。
    pub updated_at: i64,
    /// 加密凭据箱中已保存的请求头/环境变量键名。
    pub secret_keys: Vec<String>,
    /// 是否至少配置了一条加密凭据。
    pub has_secrets: bool,
}

/// 单个可复用 Skill 技能配置（支持标准 `SKILL.md` Frontmatter 导入/导出）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillRecord {
    /// 技能唯一标识。
    pub id: String,
    /// 展示名称。
    pub name: String,
    /// 一句话简介。
    #[serde(default)]
    pub description: String,
    /// 是否启用。
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// 生效作用域（全局或绑定指定版本实例）。
    #[serde(default = "default_global_scope")]
    pub scope: SessionScope,
    /// 触发提示标签（便于检索与告知模型何时采用）。
    #[serde(default)]
    pub triggers: Vec<String>,
    /// Markdown 技能工作流正文（注入第 2 层冻结开聊快照）。
    pub instructions: String,
    /// 最后更新时间戳（毫秒）。
    #[serde(default)]
    pub updated_at: i64,
}

/// 落盘在 `<AppDir>/ai_plugins.json` 的根状态。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PluginsFileState {
    /// 格式版本。
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    /// 全局单调递增的 MCP 配置修订号水位（防止同 ID 删除重建后复用旧修订号）。
    #[serde(default)]
    pub last_config_rev: u64,
    /// 已配置的 MCP 服务器列表。
    #[serde(default)]
    pub mcp_servers: Vec<McpServerRecord>,
    /// 已配置的 Skills 列表。
    #[serde(default)]
    pub skills: Vec<SkillRecord>,
}

/// 绑定到会话 `FrozenTools` 的单个 MCP 工具句柄。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct McpBoundTool {
    /// 所属 MCP 服务器 ID。
    pub server_id: String,
    /// 所属 MCP 服务器展示名。
    pub server_name: String,
    /// 冻结时所属服务器的配置修订号。
    pub server_config_rev: u64,
    /// 绑定完整传输目的地、只读策略与同步清单的 SHA-256；封面无需记录命令行或 URL。
    pub manifest_sha256: String,
    /// 所属服务器本地是否显式开启只读信任。
    pub server_read_only: bool,
    /// 原始 MCP 工具名。
    pub orig_tool_name: String,
    /// 工具说明。
    pub description: String,
    /// JSON Schema 入参定义。
    pub input_schema: Value,
    /// 最终有效只读标记（本地与远端提示逻辑与）。
    pub read_only: bool,
}

/// 前端提交的单条敏感请求头/环境变量输入（`value` 留空表示沿用加密箱内既有值）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SecretEntryInput {
    /// 请求头名或环境变量名。
    pub key: String,
    /// 新明文值；省略或留空时保留已有加密值。
    #[serde(default)]
    pub value: Option<String>,
}

const fn default_true() -> bool {
    true
}

fn default_global_scope() -> SessionScope {
    SessionScope::Global
}

const fn default_schema_version() -> u32 {
    1
}

const fn default_config_rev() -> u64 {
    1
}
