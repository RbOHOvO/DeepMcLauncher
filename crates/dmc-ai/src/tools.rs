//! 会话级冻结工具表、双向名称映射与递归 JSON 键序规范。

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

use serde_json::{json, Value};

/// 创建后在会话中共享的 OpenAI 工具表。
#[derive(Clone, Debug)]
pub struct FrozenTools {
    /// 递归按键排序的工具数组字节。
    pub tools_json: Arc<[u8]>,
    /// OpenAI 工具名到内部点分指令。
    pub tool_to_cmd: BTreeMap<String, String>,
    /// 内部点分指令到 OpenAI 工具名。
    pub cmd_to_tool: BTreeMap<String, String>,
}

impl FrozenTools {
    /// 借用冻结工具的规范参数定义；所有会话共享同一份定义。
    pub(crate) fn parameters(&self, tool: &str) -> Option<&'static Value> {
        let command = self.tool_to_cmd.get(tool)?;
        catalog().parameters.get(command.as_str())
    }

    /// 构造固定的核心工具表。执行门禁的状态变化不改变定义。
    pub fn build_default() -> Self {
        catalog().tools.clone()
    }
}

struct Catalog {
    parameters: BTreeMap<&'static str, Value>,
    tools: FrozenTools,
}

fn catalog() -> &'static Catalog {
    static CATALOG: OnceLock<Catalog> = OnceLock::new();
    CATALOG.get_or_init(|| {
        let mut parameters = BTreeMap::new();
        let mut cmd_to_tool = BTreeMap::new();
        let mut tool_to_cmd = BTreeMap::new();
        let mut tools = BTreeMap::new();
        for (command, (description, schema)) in definitions() {
            let name = encode_tool_name(command);
            let schema = canonical_json(schema);
            let tool = canonical_json(json!({
                "type": "function",
                "function": { "name": name, "description": description, "parameters": schema }
            }));
            parameters.insert(command, schema);
            cmd_to_tool.insert(command.to_owned(), name.clone());
            tool_to_cmd.insert(name.clone(), command.to_owned());
            tools.insert(name, tool);
        }
        Catalog {
            parameters,
            tools: FrozenTools {
                tools_json: serde_json::to_vec(&tools.into_values().collect::<Vec<_>>())
                    .expect("静态工具定义可序列化")
                    .into(),
                tool_to_cmd,
                cmd_to_tool,
            },
        }
    })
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

/// 递归规范化对象键序，保留数组的原始元素顺序。
pub fn canonical_json(value: Value) -> Value {
    match value {
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(key, item)| (key, canonical_json(item)))
                .collect::<BTreeMap<_, _>>()
                .into_iter()
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.into_iter().map(canonical_json).collect()),
        other => other,
    }
}

fn schema(properties: &[(&str, Value)], required: &[&str]) -> Value {
    json!({
        "type": "object",
        "properties": properties.iter().cloned().collect::<BTreeMap<_, _>>(),
        "required": required,
        "additionalProperties": false
    })
}

fn target_schema(extra: &[(&str, Value)], required: &[&str]) -> Value {
    let mut properties = vec![
        ("instance_id", string("正式实例 ID")),
        ("clone_id", string("隔离副本 ID")),
    ];
    properties.extend_from_slice(extra);
    let mut value = schema(&properties, required);
    value["oneOf"] = json!([{"required": ["instance_id"]}, {"required": ["clone_id"]}]);
    value
}

fn string(description: &str) -> Value {
    json!({"type": "string", "description": description})
}

fn count(minimum: u32, description: &str) -> Value {
    json!({"type": "integer", "minimum": minimum, "description": description})
}

fn definitions() -> [(&'static str, (&'static str, Value)); 20] {
    let clone = || [("clone_id", string("隔离副本 ID"))];
    let instance = || [("instance_id", string("正式实例 ID"))];
    let run = || ("run_id", string("游戏运行 ID"));
    let path = || ("rel_path", string("实例或副本内的相对路径"));
    let file = || ("rel_path", string("mods 目录内的模组相对路径"));
    let offset = || ("offset_line", count(0, "起始行，从零开始"));
    let limit = || ("limit_lines", count(1, "读取的最大行数"));

    [
        (
            "instance.list",
            ("列出正式实例及游戏版本", schema(&[], &[])),
        ),
        (
            "instance.clone",
            (
                "创建默认禁用钩子且不带正式存档的隔离副本",
                schema(&instance(), &["instance_id"]),
            ),
        ),
        (
            "instance.diff_clone",
            (
                "比较副本与正式实例的模组和配置变更",
                schema(&clone(), &["clone_id"]),
            ),
        ),
        (
            "instance.apply_clone",
            (
                "提交选定的副本变更，等待界面确认",
                schema(
                    &[
                        clone()[0].clone(),
                        (
                            "selected_items",
                            json!({"type":"array", "items": string("选中的变更 ID")}),
                        ),
                    ],
                    &["clone_id"],
                ),
            ),
        ),
        (
            "instance.discard_clone",
            ("清理用完的隔离副本", schema(&clone(), &["clone_id"])),
        ),
        (
            "jar.inspect",
            (
                "体检模组、套娃 JAR、前置缺失和加载顺序",
                target_schema(&[], &[]),
            ),
        ),
        (
            "crash.analyze",
            (
                "分析本次运行的崩溃根因与嫌疑模组",
                schema(&[run()], &["run_id"]),
            ),
        ),
        (
            "content.search",
            (
                "查询市场和中文词典，核验真实模组及兼容性",
                schema(
                    &[
                        ("query", string("名称、关键词或 slug")),
                        ("mc_version", string("Minecraft 版本")),
                        (
                            "loader",
                            json!({"type":"string", "enum":["vanilla","fabric","neoforge","forge","quilt"]}),
                        ),
                        ("limit", count(1, "最多返回的条数")),
                    ],
                    &["query"],
                ),
            ),
        ),
        ("mod.list", ("列出模组和启停状态", target_schema(&[], &[]))),
        (
            "mod.install",
            (
                "安装已核实兼容的模组版本及其必要前置",
                target_schema(
                    &[
                        (
                            "provider",
                            json!({"type":"string", "enum":["modrinth","curseforge"]}),
                        ),
                        ("project_id", string("已核实的项目 ID")),
                        ("version_id", string("已核实的版本 ID")),
                    ],
                    &["provider", "project_id", "version_id"],
                ),
            ),
        ),
        (
            "mod.toggle",
            (
                "启用或停用一个模组",
                target_schema(
                    &[file(), ("enabled", json!({"type":"boolean"}))],
                    &["rel_path", "enabled"],
                ),
            ),
        ),
        (
            "mod.remove",
            (
                "移除指定模组，正式实例的旧件进入回收区",
                target_schema(&[file()], &["rel_path"]),
            ),
        ),
        (
            "mc.launch",
            ("启动游戏，排错时使用隔离测试副本", target_schema(&[], &[])),
        ),
        (
            "mc.stop",
            ("停止指定的游戏运行", schema(&[run()], &["run_id"])),
        ),
        (
            "log.read",
            (
                "读取一段已脱敏的游戏运行日志",
                schema(
                    &[run(), ("tail_lines", count(1, "从末尾读取的行数"))],
                    &["run_id"],
                ),
            ),
        ),
        (
            "workspace.read",
            (
                "分页读取沙盒内文本",
                target_schema(&[path(), offset(), limit()], &["rel_path"]),
            ),
        ),
        (
            "workspace.edit",
            (
                "在沙盒内替换唯一精确匹配的一段文本",
                target_schema(
                    &[path(), ("old", string("原文")), ("new", string("替换为"))],
                    &["rel_path", "old", "new"],
                ),
            ),
        ),
        (
            "workspace.search",
            (
                "在沙盒内搜索文本",
                target_schema(
                    &[
                        path(),
                        ("query", string("待查找文本")),
                        ("case_insensitive", json!({"type":"boolean"})),
                    ],
                    &["rel_path", "query"],
                ),
            ),
        ),
        (
            "artifact.read",
            (
                "分页读取当前会话的已脱敏工具产物",
                schema(
                    &[
                        ("artifact_id", string("工具结果给出的产物 ID")),
                        offset(),
                        limit(),
                    ],
                    &["artifact_id", "offset_line", "limit_lines"],
                ),
            ),
        ),
        (
            "goal.update",
            (
                "追加目标和当前进度卡",
                schema(
                    &[
                        ("goal", string("当前目标")),
                        ("progress", string("已经完成和接下来要做的事")),
                    ],
                    &["goal", "progress"],
                ),
            ),
        ),
    ]
}
