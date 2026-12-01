//! 桌面端 AI 插件中心（MCP 服务器与 Skills 技能）参数模型与确定性 Schema 导出。

use schemars::{schema_for, JsonSchema};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::diary::SessionScope;
use crate::plugins::SecretEntryInput;
use crate::tools::canonical_json;

fn default_true() -> bool {
    true
}

fn default_global_scope() -> SessionScope {
    SessionScope::Global
}

/// MCP 传输类型参数（兼容 `http` 与 `stdio` 两种模式）。
#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum AiMcpTransportInput {
    /// Streamable HTTP / HTTP+SSE 端点。
    Http {
        /// MCP HTTP(S) 端点地址。
        url: String,
    },
    /// 本机 Stdio 子进程。
    Stdio {
        /// 可执行命令。
        command: String,
        /// 启动参数数组。
        #[serde(default)]
        args: Vec<String>,
    },
}

/// 新增或更新 MCP 服务器配置参数（敏感请求头/环境变量仅写入加密凭据箱）。
#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AiMcpUpsertParams {
    /// Require the generated or supplied ID to be absent.
    #[serde(default)]
    pub create_only: bool,
    /// 唯一标识（留空则按名称生成安全 slug）。
    #[serde(default)]
    pub id: Option<String>,
    /// 展示名称。
    pub name: String,
    /// 简短说明。
    #[serde(default)]
    pub description: String,
    /// 是否启用。
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// 传输方式与非敏感参数。
    pub transport: AiMcpTransportInput,
    /// 是否将该服务器工具整体视为只读。
    #[serde(default)]
    pub read_only: bool,
    /// 可选敏感请求头（HTTP）或环境变量（Stdio）列表；留空值保持既有加密值不变。
    #[serde(default)]
    pub secret_entries: Option<Vec<SecretEntryInput>>,
}

/// 测试 MCP 服务器连通性并同步工具目录参数（支持按已保存 ID 或临时表单直测）。
#[derive(Clone, Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AiMcpTestParams {
    /// 可选的已保存 MCP 服务器 ID（提供时成功探测结果会自动写回发现工具清单）。
    #[serde(default)]
    pub id: Option<String>,
    /// 可选覆盖的临时传输配置。
    #[serde(default)]
    pub transport: Option<AiMcpTransportInput>,
    /// 可选覆盖的临时敏感请求头或环境变量。
    #[serde(default)]
    pub secret_entries: Option<Vec<SecretEntryInput>>,
}

/// 新增、更新或通过 `SKILL.md` 导入 Skill 技能参数。
#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AiSkillUpsertParams {
    /// Require the generated or supplied ID to be absent.
    #[serde(default)]
    pub create_only: bool,
    /// 可选直接粘贴的完整 `SKILL.md` 文本（提供时自动解析 frontmatter 与正文）。
    #[serde(default)]
    pub raw_skill_md: Option<String>,
    /// 技能唯一标识（留空则按名称生成 slug）。
    #[serde(default)]
    pub id: Option<String>,
    /// 展示名称。
    #[serde(default)]
    pub name: Option<String>,
    /// 一句话简介。
    #[serde(default)]
    pub description: Option<String>,
    /// 是否启用。
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// 生效作用域（默认全局，也可限定至指定版本实例）。
    #[serde(default = "default_global_scope")]
    pub scope: SessionScope,
    /// 触发关键词标签。
    #[serde(default)]
    pub triggers: Option<Vec<String>>,
    /// Markdown 技能工作流正文。
    #[serde(default)]
    pub instructions: Option<String>,
}

/// 删除单个 MCP 服务器或 Skill 参数。
#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AiPluginDeleteParams {
    /// 目标唯一标识。
    pub id: String,
}

/// 切换单个 MCP 服务器或 Skill 启停状态参数。
#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AiPluginToggleParams {
    /// 目标唯一标识。
    pub id: String,
    /// 目标启停状态。
    pub enabled: bool,
}

fn make<T: JsonSchema>(
    command: &'static str,
    description: &str,
    risk: &str,
) -> (&'static str, Value) {
    (
        command,
        canonical_json(json!({
            "command": command,
            "description": description,
            "risk_policy": risk,
            "offline_supported": false,
            "params_schema": schema_for!(T),
        })),
    )
}

/// 返回 8 条插件中心指令的确定性 Schema 条目。
pub(super) fn plugins_schema_entries() -> [(&'static str, Value); 8] {
    use super::EmptyAiParams;
    [
        make::<AiPluginDeleteParams>(
            "ai.mcp_delete",
            "删除指定 MCP 服务器配置及其加密凭据",
            "safe",
        ),
        make::<AiMcpTestParams>("ai.mcp_test", "探测 MCP 服务器连通性并同步工具清单", "safe"),
        make::<AiPluginToggleParams>("ai.mcp_toggle", "启用或停用指定 MCP 服务器", "safe"),
        make::<AiMcpUpsertParams>(
            "ai.mcp_upsert",
            "新增或更新 MCP 服务器配置并安全存储请求头与环境变量密钥",
            "safe",
        ),
        make::<EmptyAiParams>(
            "ai.plugins_get",
            "获取内置工具、MCP 服务器脱敏配置与 Skills 技能全量快照",
            "safe",
        ),
        make::<AiPluginDeleteParams>("ai.skill_delete", "删除指定 Skill 技能", "safe"),
        make::<AiPluginToggleParams>("ai.skill_toggle", "启用或停用指定 Skill 技能", "safe"),
        make::<AiSkillUpsertParams>(
            "ai.skill_upsert",
            "新增、更新或从 SKILL.md 导入 Skill 技能",
            "safe",
        ),
    ]
}
