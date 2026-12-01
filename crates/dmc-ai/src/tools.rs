//! 会话级冻结工具表、双向名称映射、工具目录元数据与递归 JSON 键序规范。

mod catalog;
mod definitions;
mod definitions_launcher;
mod definitions_mc;

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

use catalog::catalog;

use dmc_core::security::{RedactionExit, Redactor};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// Built-in tool vocabulary pinned in the session cover. Missing legacy values decode to V1.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BuiltinCatalogVersion {
    /// Original 35 launcher tools.
    #[default]
    V1,
    /// Includes deterministic preflight and clone bisection.
    V2,
}

/// 供界面工具面板展示的单个内置工具说明。
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ToolDescriptor {
    /// 内部点分指令名。
    pub command: String,
    /// OpenAI 工具名。
    pub tool_name: String,
    /// 中文说明。
    pub description: String,
    /// 读写分类（`read_only` 或 `mutating`）。
    pub access_mode: &'static str,
}

use crate::plugins::McpBoundTool;

/// 创建后在会话中共享的 OpenAI 工具表（冻结内置启动器工具 + 可选会话冻结 MCP 工具）。
#[derive(Clone, Debug)]
pub struct FrozenTools(Arc<FrozenToolSet>);

/// 一个不可分割的目录版本。Prompt 和调度器克隆句柄时共享同一棵 Schema 树和名称映射。
#[derive(Clone, Debug)]
pub struct FrozenToolSet {
    builtin_catalog_version: BuiltinCatalogVersion,
    encoded: Arc<[u8]>,
    layer1: OnceLock<Arc<[u8]>>,
    /// 递归按键排序的工具数组字节。
    pub tools_json: Arc<[u8]>,
    /// 与 `tools_json` 字节严格等价的预解析规范 `Value` 数组（避免每步重解析 JSON）。
    tools_value: Arc<Value>,
    /// OpenAI 工具名到内部点分指令。
    pub tool_to_cmd: BTreeMap<String, String>,
    /// 内部点分指令到 OpenAI 工具名。
    pub cmd_to_tool: BTreeMap<String, String>,
    extra_parameters: Arc<BTreeMap<String, Value>>,
    mcp_bindings: Arc<BTreeMap<String, McpBoundTool>>,
}

impl std::ops::Deref for FrozenTools {
    type Target = FrozenToolSet;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl std::ops::DerefMut for FrozenTools {
    fn deref_mut(&mut self) -> &mut Self::Target {
        Arc::make_mut(&mut self.0)
    }
}

impl FrozenTools {
    /// 系统规则与工具字节组成 INV-07 第一层。一份已编译目录只拼接一次完整前缀。
    pub(crate) fn layer1_prefix(&self, system_prompt: &'static str) -> Arc<[u8]> {
        self.layer1
            .get_or_init(|| {
                [system_prompt.as_bytes(), b"\n", self.encoded.as_ref()]
                    .concat()
                    .into()
            })
            .clone()
    }

    /// 发送时仅借用和私有工具树一起编译的字节，公开展示字段的变化不会绕过请求脱敏。
    pub(crate) fn encoded_tools(&self) -> &Arc<[u8]> {
        &self.encoded
    }

    /// 借用已预解析且规范按键排序的工具数组 `Value`。
    pub(crate) fn tools_value(&self) -> &Value {
        &self.tools_value
    }

    /// 借用冻结工具的规范参数定义（优先命中静态内置表，其次命中会话冻结 MCP 表）。
    pub(crate) fn parameters(&self, tool: &str) -> Option<&Value> {
        let command = self.tool_to_cmd.get(tool)?;
        catalog(self.builtin_catalog_version)
            .parameters
            .get(command.as_str())
            .or_else(|| self.extra_parameters.get(command.as_str()))
    }

    /// 按内部命令名查找绑定的 MCP 工具元数据。
    pub(crate) fn mcp_binding(&self, command: &str) -> Option<&McpBoundTool> {
        self.mcp_bindings.get(command)
    }

    /// 将模型返回的 OpenAI 工具名还原为内部指令名（内置工具或 `mcp.<server>.<tool>`）。
    pub(crate) fn command_for_tool(&self, tool: &str) -> String {
        self.tool_to_cmd
            .get(tool)
            .cloned()
            .or_else(|| decode_tool_name(tool))
            .unwrap_or_else(|| tool.to_owned())
    }

    /// 构造固定的核心工具表。执行门禁的状态变化不改变定义。
    pub fn build_default() -> Self {
        Self::for_version(BuiltinCatalogVersion::V1)
    }

    /// Compile or reuse the immutable built-ins for one cover revision.
    pub fn for_version(version: BuiltinCatalogVersion) -> Self {
        catalog(version).tools.clone()
    }

    /// 基于核心工具表按确定性 `BTreeMap` 顺序叠加已启用的 MCP 工具；无 MCP 工具时原样返回默认表。
    pub fn with_mcp_tools(bindings: &[McpBoundTool]) -> Self {
        Self::build_with_mcp_tools(BuiltinCatalogVersion::V1, bindings, None)
    }

    /// 叠加已启用的 MCP 工具，并对外部描述与参数 Schema 预执行 `LlmRequest` 脱敏及规范化。
    pub fn with_mcp_tools_redacted(bindings: &[McpBoundTool], redactor: &Redactor) -> Self {
        Self::build_with_mcp_tools(BuiltinCatalogVersion::V1, bindings, Some(redactor))
    }

    pub(crate) fn build_with_mcp_tools(
        version: BuiltinCatalogVersion,
        bindings: &[McpBoundTool],
        redactor: Option<&Redactor>,
    ) -> Self {
        if bindings.is_empty() {
            return Self::for_version(version);
        }
        let base = catalog(version);
        let mut tool_to_cmd = base.tools.tool_to_cmd.clone();
        let mut cmd_to_tool = base.tools.cmd_to_tool.clone();
        let mut extra_parameters = BTreeMap::new();
        let mut mcp_bindings = BTreeMap::new();
        // 核心条目已在进程目录中规范化。仅在编译新清单时复制一次，避免重新生成、递归排序核心 Schema。
        let mut tools: BTreeMap<_, _> = base
            .tools
            .tool_to_cmd
            .keys()
            .cloned()
            .zip(
                base.tools
                    .tools_value()
                    .as_array()
                    .expect("核心目录为工具数组")
                    .iter()
                    .cloned(),
            )
            .collect();
        for binding in bindings {
            let cmd = format!("mcp.{}.{}", binding.server_id, binding.orig_tool_name);
            let mut fn_name = encode_mcp_tool_name(&binding.server_id, &binding.orig_tool_name);
            let mut suffix = 2usize;
            while tools.contains_key(&fn_name) {
                let tag = format!("_{suffix}");
                let base_len = 64usize.saturating_sub(tag.len());
                fn_name = format!("{}{}", &fn_name[..fn_name.len().min(base_len)], tag);
                suffix += 1;
            }
            let raw_desc = if binding.description.trim().is_empty() {
                format!("[MCP:{}] {}", binding.server_name, binding.orig_tool_name)
            } else {
                format!(
                    "[MCP:{}] {}",
                    binding.server_name,
                    binding.description.trim()
                )
            };
            let desc = match redactor {
                Some(r) => r.redact_for_exit(RedactionExit::LlmRequest, &raw_desc),
                None => raw_desc,
            };
            let mut schema = normalize_mcp_schema(&binding.input_schema);
            if let Some(r) = redactor {
                if crate::diary::redact_value(r, RedactionExit::LlmRequest, &mut schema).is_err() {
                    schema = json!({ "type": "object", "properties": {} });
                }
                schema = normalize_mcp_schema(&schema);
            }
            tools.insert(
                fn_name.clone(),
                canonical_json(json!({
                    "type": "function",
                    "function": { "name": fn_name, "description": desc, "parameters": schema }
                })),
            );
            tool_to_cmd.insert(fn_name.clone(), cmd.clone());
            cmd_to_tool.insert(cmd.clone(), fn_name);
            extra_parameters.insert(cmd.clone(), schema);
            mcp_bindings.insert(cmd, binding.clone());
        }
        let tools_array = Value::Array(tools.into_values().collect());
        let tools_json: Arc<[u8]> = serde_json::to_vec(&tools_array)
            .unwrap_or_else(|_| b"[]".to_vec())
            .into();
        Self(Arc::new(FrozenToolSet {
            builtin_catalog_version: version,
            encoded: Arc::clone(&tools_json),
            layer1: OnceLock::new(),
            tools_json,
            tools_value: Arc::new(tools_array),
            tool_to_cmd,
            cmd_to_tool,
            extra_parameters: Arc::new(extra_parameters),
            mcp_bindings: Arc::new(mcp_bindings),
        }))
    }
}

fn encode_mcp_tool_name(server_id: &str, tool_name: &str) -> String {
    let sanitize = |raw: &str| -> String {
        let mut s: String = raw
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '_' | '-') {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        while s.contains("__") {
            s = s.replace("__", "_");
        }
        s.trim_matches('_').to_owned()
    };
    let srv = sanitize(server_id);
    let act = sanitize(tool_name);
    let mut full = format!(
        "mcp__{}__{}",
        if srv.is_empty() { "srv" } else { &srv },
        if act.is_empty() { "tool" } else { &act }
    );
    if full.len() > 64 {
        full.truncate(64);
        full = full.trim_end_matches('_').to_owned();
    }
    full
}

fn normalize_mcp_schema(raw: &Value) -> Value {
    let mut obj = raw.as_object().cloned().unwrap_or_default();
    obj.insert("type".to_owned(), Value::String("object".to_owned()));
    if !obj.get("properties").is_some_and(Value::is_object) {
        obj.insert("properties".to_owned(), json!({}));
    }
    if matches!(obj.get("required"), Some(Value::Null)) {
        obj.remove("required");
    }
    canonical_json(Value::Object(obj))
}

/// 导出全部冻结内置工具的结构化目录（按键稳定排序）。
pub fn catalog_descriptors() -> Vec<ToolDescriptor> {
    catalog(BuiltinCatalogVersion::V2).descriptors.clone()
}

/// 将核心点分名称编码为 OpenAI 允许的名称。
pub fn encode_tool_name(command: &str) -> String {
    command.replace('.', "__")
}

/// 解析合规的核心点分名称编码。
pub fn decode_tool_name(tool: &str) -> Option<String> {
    let (namespace, action) = tool.split_once("__")?;
    let valid_part = |part: &str| {
        !part.is_empty()
            && part.as_bytes()[0].is_ascii_alphabetic()
            && !part.ends_with('_')
            && part
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
            && !part.contains("__")
    };
    (valid_part(namespace) && valid_part(action)).then(|| format!("{namespace}.{action}"))
}

/// 检查 JSON 对象及其所有嵌套对象的键序是否已按字典序排列。
pub(crate) fn is_canonical_json(value: &Value) -> bool {
    match value {
        Value::Object(map) => {
            let mut prev: Option<&str> = None;
            for (key, item) in map {
                if prev.is_some_and(|p| p > key.as_str()) || !is_canonical_json(item) {
                    return false;
                }
                prev = Some(key.as_str());
            }
            true
        }
        Value::Array(items) => items.iter().all(is_canonical_json),
        _ => true,
    }
}

/// 递归按字典序排序对象，保留数组顺序。使用 BTreeMap 后端时无需遍历。
pub fn canonical_json(mut value: Value) -> Value {
    value.sort_all_objects();
    value
}
