//! 桌面端 `ai.*` 指令的参数模型、安全视图与确定性 JSON Schema 导出。

use dmc_core::{CommandSchemaMap, DmcError, DmcResult, ReasoningReplayPolicy};
use schemars::{schema_for, JsonSchema};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::diary::{ForkOrigin, SessionScope};
use crate::prompt::HostSummary;
use crate::tools::canonical_json;

fn default_role() -> String {
    "primary".to_owned()
}

const fn default_context_window() -> u32 {
    65_536
}

/// 无参桌面 AI 指令输入。
#[derive(Clone, Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EmptyAiParams {}

/// 新增或更新模型档案参数（`api_key` 仅单向写入加密凭据箱，绝不落入 `config.toml`）。
#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AiProfileUpsertParams {
    /// 档案唯一标识。
    pub id: String,
    /// 界面展示名称。
    pub name: String,
    /// OpenAI 兼容接口根地址。
    pub base_url: String,
    /// 远端模型标识。
    pub model_id: String,
    /// 档案角色（如 `primary`）。
    #[serde(default = "default_role")]
    pub role: String,
    /// 模型上下文窗口大小（Token）。
    #[serde(default = "default_context_window")]
    pub context_window: u32,
    /// 历史思考链回放策略。
    #[serde(default)]
    pub reasoning_replay_policy: ReasoningReplayPolicy,
    /// 是否设为同角色下的当前激活模型。
    #[serde(default)]
    pub is_active: bool,
    /// 可选的新 API Key（省略或留空时保留凭据箱内既有密钥）。
    #[serde(default)]
    pub api_key: Option<String>,
}

/// 删除指定模型档案参数。
#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AiProfileDeleteParams {
    /// 待删除的模型档案 ID。
    pub id: String,
}

/// 测试模型连通性参数（支持按已保存 `id` 测试，或直传表单临时字段测试）。
#[derive(Clone, Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AiProfileTestParams {
    /// 可选的已保存模型档案 ID。
    #[serde(default)]
    pub id: Option<String>,
    /// 可选覆盖的接口根地址。
    #[serde(default)]
    pub base_url: Option<String>,
    /// 可选覆盖的模型标识。
    #[serde(default)]
    pub model_id: Option<String>,
    /// 可选覆盖的临时测试 API Key。
    #[serde(default)]
    pub api_key: Option<String>,
}

/// 按作用域列出历史会话参数。
#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AiSessionListParams {
    /// 全局或指定实例作用域。
    pub scope: SessionScope,
}

/// 打开既有会话或新建会话参数。
#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AiSessionOpenParams {
    /// 全局或指定实例作用域。
    pub scope: SessionScope,
    /// 已有会话 ID；省略时自动分配新会话 ID。
    #[serde(default)]
    pub session_id: Option<String>,
    /// 首次建聊时采集的可选宿主机硬件摘要。
    #[serde(default)]
    pub host_summary: Option<HostSummary>,
}

/// 从指定序号分叉历史会话参数。
#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AiSessionForkParams {
    /// 会话所属作用域。
    pub scope: SessionScope,
    /// 源会话 ID。
    pub source_session_id: String,
    /// 包含在新分支内的最大事件序号（从 0 起算）。
    pub from_seq: u64,
    /// 可选指定新会话 ID；省略时自动生成。
    #[serde(default)]
    pub new_session_id: Option<String>,
}

/// 发送玩家消息并驱动流式工具循环参数。
#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AiSendMessageParams {
    /// 会话所属作用域。
    pub scope: SessionScope,
    /// 目标会话 ID。
    pub session_id: String,
    /// 玩家输入正文。
    pub text: String,
    /// 可选指定本轮使用的模型档案 ID。
    #[serde(default)]
    pub profile_id: Option<String>,
    /// 一键排错附带的运行 ID。
    #[serde(default)]
    pub attached_run_id: Option<String>,
    /// 可选宿主机硬件摘要。
    #[serde(default)]
    pub host_summary: Option<HostSummary>,
}

/// 取消正在生成的会话轮次参数。
#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AiCancelParams {
    /// 目标会话 ID。
    pub session_id: String,
}

/// 执行单轮快捷撤回参数。
#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AiUndoTurnParams {
    /// 会话所属作用域。
    pub scope: SessionScope,
    /// 包含权威撤回记录的会话。
    pub session_id: String,
    /// 待撤回的玩家轮次。
    pub turn_id: String,
    /// 待回滚的正式实例。
    pub instance_id: String,
}

/// 实时评估副本变更勾选卡参数。
#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AiEvaluateCloneDiffParams {
    /// 目标隔离副本 ID。
    pub clone_id: String,
    /// 玩家当前勾选的相对路径集合；省略表示默认全选。
    #[serde(default)]
    pub selected_paths: Option<Vec<String>>,
}

/// 向前端公开的模型档案脱敏视图（绝不含明文 API Key，守住 `INV-04`）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiProfileSafeView {
    /// 档案唯一标识。
    pub id: String,
    /// 展示名称。
    pub name: String,
    /// 接口根地址。
    pub base_url: String,
    /// 模型标识。
    pub model_id: String,
    /// 档案角色。
    pub role: String,
    /// 上下文窗口大小。
    pub context_window: u32,
    /// 思考链回放策略。
    pub reasoning_replay_policy: ReasoningReplayPolicy,
    /// 是否激活。
    pub is_active: bool,
    /// 加密凭据箱内是否已配置非空 API Key。
    pub has_api_key: bool,
}

/// 模型连通性探针结果（所有异常说明均经脱敏处理）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiProfileTestOutcome {
    /// 探针请求是否成功连通。
    pub ok: bool,
    /// 往返耗时（毫秒）。
    pub latency_ms: u64,
    /// 测试的目标模型标识。
    pub model_id: String,
    /// 脱敏后的状态说明或错误提示。
    pub message: String,
}

/// 会话列表条目摘要。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiSessionSummary {
    /// 会话 ID。
    pub session_id: String,
    /// 会话作用域。
    pub scope: SessionScope,
    /// 创建时间戳（毫秒）。
    pub created_at: i64,
    /// 文件最后修改时间戳（毫秒）。
    pub modified_at: i64,
    /// 已落盘事件条数。
    pub event_count: usize,
    /// 可选分叉来源。
    pub forked_from: Option<ForkOrigin>,
    /// 最近一条玩家提问预览。
    pub last_user_preview: Option<String>,
}

fn schema_entry<T: JsonSchema>(command: &str, description: &str, risk: &str) -> Value {
    canonical_json(json!({
        "command": command,
        "description": description,
        "risk_policy": risk,
        "offline_supported": false,
        "params_schema": schema_for!(T),
    }))
}

/// 导出全部或指定 `ai.*` 桌面指令的 `BTreeMap` 确定性 JSON Schema。
pub fn export_ai_command_schemas(filter: Option<&str>) -> DmcResult<CommandSchemaMap> {
    let entries = [
        (
            "ai.cancel",
            schema_entry::<AiCancelParams>(
                "ai.cancel",
                "取消指定会话正在执行的模型与安全工具",
                "safe",
            ),
        ),
        (
            "ai.evaluate_clone_diff_card",
            schema_entry::<AiEvaluateCloneDiffParams>(
                "ai.evaluate_clone_diff_card",
                "计算副本三方差异及部分勾选验证状态",
                "safe",
            ),
        ),
        (
            "ai.profile_delete",
            schema_entry::<AiProfileDeleteParams>(
                "ai.profile_delete",
                "删除模型档案及对应加密凭据",
                "safe",
            ),
        ),
        (
            "ai.profile_list",
            schema_entry::<EmptyAiParams>(
                "ai.profile_list",
                "列出脱敏模型档案与密钥就绪状态",
                "safe",
            ),
        ),
        (
            "ai.profile_test",
            schema_entry::<AiProfileTestParams>(
                "ai.profile_test",
                "发送最小脱敏探针测试模型连通性",
                "safe",
            ),
        ),
        (
            "ai.profile_upsert",
            schema_entry::<AiProfileUpsertParams>(
                "ai.profile_upsert",
                "新增或更新模型档案并安全存储密钥",
                "safe",
            ),
        ),
        (
            "ai.send_message",
            schema_entry::<AiSendMessageParams>(
                "ai.send_message",
                "在会话中发送消息并执行流式工具循环",
                "dynamic",
            ),
        ),
        (
            "ai.session_fork",
            schema_entry::<AiSessionForkParams>(
                "ai.session_fork",
                "从指定历史序号分叉新会话",
                "safe",
            ),
        ),
        (
            "ai.session_list",
            schema_entry::<AiSessionListParams>(
                "ai.session_list",
                "按修改时间降序列出作用域内的会话",
                "safe",
            ),
        ),
        (
            "ai.session_open",
            schema_entry::<AiSessionOpenParams>(
                "ai.session_open",
                "打开并自动恢复会话或创建新会话",
                "safe",
            ),
        ),
        (
            "ai.undo_turn",
            schema_entry::<AiUndoTurnParams>(
                "ai.undo_turn",
                "在单实例写锁内复核指纹并撤回连续修订段",
                "safe",
            ),
        ),
    ];
    let mut map = CommandSchemaMap::new();
    for (name, value) in entries {
        if filter.is_none_or(|target| target == name) {
            map.insert(name.to_owned(), value);
        }
    }
    if let Some(unknown) = filter.filter(|_| map.is_empty()) {
        return Err(DmcError::not_found(format!("未知 AI 桌面命令 {unknown}。")));
    }
    Ok(map)
}

/// 合并 `dmc-core` 全量核心命令与 `dmc-ai` 桌面命令的确定性 JSON Schema 字典。
pub fn export_desktop_command_schemas(filter: Option<&str>) -> DmcResult<CommandSchemaMap> {
    if let Some(cmd) = filter {
        if cmd.starts_with("ai.") {
            return export_ai_command_schemas(Some(cmd));
        }
        return dmc_core::export_command_schemas(Some(cmd));
    }
    let mut all = dmc_core::export_command_schemas(None)?;
    for (k, v) in export_ai_command_schemas(None)? {
        all.insert(k, canonical_json(v));
    }
    Ok(all)
}
