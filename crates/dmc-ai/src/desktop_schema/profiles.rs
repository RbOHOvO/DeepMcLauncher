//! 模型档案桌面协议；写入参数可携带密钥，读取结果只提供密钥是否存在。

use dmc_core::ReasoningReplayPolicy;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

fn default_role() -> String {
    "primary".to_owned()
}

const fn default_context_window() -> u32 {
    1_048_576
}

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
