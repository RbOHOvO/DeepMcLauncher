//! 精简 Harness 扩展指令 Schema：会话删除、手动压缩、工作区文件列举与模型列表自动拉取。

use schemars::{schema_for, JsonSchema};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::diary::SessionScope;
use crate::tools::canonical_json;

/// 删除历史会话参数。
#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AiSessionDeleteParams {
    /// 会话作用域。
    pub scope: SessionScope,
    /// 待删除会话 ID。
    pub session_id: String,
}

/// 手动触发上下文压缩参数（`/compact`）。
#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AiSessionCompactParams {
    /// 会话作用域。
    pub scope: SessionScope,
    /// 目标会话 ID。
    pub session_id: String,
    /// 保留最近多少个完整玩家轮次原文（默认 2，至少 1）。
    #[serde(default)]
    pub keep_recent_turns: Option<usize>,
    /// 本次压缩使用的模型档案，省略时沿用会话的档案。
    #[serde(default)]
    pub profile_id: Option<String>,
}

/// 列举工作区安全文件（供 `@file` 补全）参数。
#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AiWorkspaceFilesParams {
    /// 会话作用域（全局时返回空列表）。
    pub scope: SessionScope,
    /// 可选路径子串筛选词。
    #[serde(default)]
    pub query: Option<String>,
    /// 最多返回条数（上限 200）。
    #[serde(default)]
    pub limit: Option<usize>,
}

/// 自动拉取 OpenAI 兼容服务端可用模型列表参数（只需地址与可选密钥/已存档案 ID）。
#[derive(Clone, Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AiProfileModelsParams {
    /// 可选已保存模型档案 ID（留空 api_key 时复用已加密密钥）。
    #[serde(default)]
    pub id: Option<String>,
    /// 可选覆盖的接口根地址。
    #[serde(default)]
    pub base_url: Option<String>,
    /// 可选临时 API Key（不落盘，仅用于拉取模型列表）。
    #[serde(default)]
    pub api_key: Option<String>,
}

/// 读取全局偏好记忆与可选版本笔记（`.dmc/PROJECT.md`）参数。
#[derive(Clone, Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AiMemoryGetParams {
    /// 可选目标版本 ID。
    #[serde(default)]
    pub instance_id: Option<String>,
}

/// 保存全局偏好记忆或版本笔记参数。
#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AiMemorySetParams {
    /// 写入目标：`global` 或 `instance`。
    pub scope: String,
    /// `scope == "instance"` 时必填版本 ID。
    #[serde(default)]
    pub instance_id: Option<String>,
    /// Markdown 正文（留空则清空文件）。
    pub content: String,
    /// SHA-256 of the full raw document observed by the editor.
    #[serde(default)]
    pub expected_sha256: Option<String>,
    /// Require that the document is still absent.
    #[serde(default)]
    pub expected_absent: bool,
}

/// 跨作用域会话全文检索参数。
#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AiSessionSearchParams {
    /// 检索关键词。
    pub query: String,
    /// 可选限定单个作用域；省略时跨全局与全部版本检索。
    #[serde(default)]
    pub scope: Option<SessionScope>,
    /// 最大返回条数（默认 20，上限 50）。
    #[serde(default)]
    pub limit: Option<usize>,
}

/// 读取当前已登记会话的单个图片附件参数。
#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AiReadImageParams {
    /// 所属会话 ID。
    pub session_id: String,
    /// 图片附件 ID（`img_<ULID>`）。
    pub attachment_id: String,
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

/// 返回 9 条精简扩展指令的确定性 Schema 条目。
pub(super) fn harness_schema_entries() -> [(&'static str, Value); 9] {
    use super::EmptyAiParams;
    [
        make::<AiMemoryGetParams>("ai.memory_get", "读取跨会话全局偏好记忆与版本笔记", "safe"),
        make::<AiMemorySetParams>("ai.memory_set", "保存跨会话全局偏好记忆或版本笔记", "safe"),
        make::<AiProfileModelsParams>(
            "ai.profile_models",
            "仅凭接口地址与密钥自动获取可用模型列表",
            "safe",
        ),
        make::<AiReadImageParams>("ai.read_image", "读取会话附带的图片附件 Data URL", "safe"),
        make::<AiSessionCompactParams>(
            "ai.session_compact",
            "手动触发闭合边界上下文压缩（/compact）",
            "safe",
        ),
        make::<AiSessionDeleteParams>("ai.session_delete", "删除历史会话日记与对应产物", "safe"),
        make::<AiSessionSearchParams>(
            "ai.session_search",
            "跨作用域全文检索历史会话正文与标题",
            "safe",
        ),
        make::<EmptyAiParams>("ai.tools_list", "导出全部冻结内置工具目录", "safe"),
        make::<AiWorkspaceFilesParams>(
            "ai.workspace_files",
            "列出实例沙盒内可供 @ 引用的相对文件路径",
            "safe",
        ),
    ]
}
