//! 首次使用时编译核心工具；排序后的数组、名称映射和目录元数据在所有会话间共享。

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

use serde_json::{json, Value};

use super::{
    canonical_json, definitions, definitions_mc, encode_tool_name, BuiltinCatalogVersion,
    FrozenToolSet, FrozenTools, ToolDescriptor,
};

pub(super) struct Catalog {
    pub(super) parameters: BTreeMap<&'static str, Value>,
    pub(super) tools: FrozenTools,
    pub(super) descriptors: Vec<ToolDescriptor>,
}

pub(super) fn catalog(version: BuiltinCatalogVersion) -> &'static Catalog {
    static V1: OnceLock<Catalog> = OnceLock::new();
    static V2: OnceLock<Catalog> = OnceLock::new();
    let slot = match version {
        BuiltinCatalogVersion::V1 => &V1,
        BuiltinCatalogVersion::V2 => &V2,
    };
    slot.get_or_init(|| {
        let mut parameters = BTreeMap::new();
        let mut cmd_to_tool = BTreeMap::new();
        let mut tool_to_cmd = BTreeMap::new();
        let mut tools = BTreeMap::new();
        let mut descriptors = BTreeMap::new();
        let mut entries = definitions::definitions();
        if version == BuiltinCatalogVersion::V2 {
            entries.extend(definitions_mc::definitions());
        }
        for (command, (description, schema)) in entries {
            let name = encode_tool_name(command);
            let schema = canonical_json(schema);
            let tool = canonical_json(json!({
                "type": "function",
                "function": { "name": name, "description": description, "parameters": schema }
            }));
            let access_mode = match command {
                "instance.create"
                | "instance.update"
                | "instance.clone"
                | "instance.apply_clone"
                | "instance.discard_clone"
                | "mc.install_instance"
                | "mc.change_loader"
                | "mc.verify_instance"
                | "content.install"
                | "mod.install"
                | "mod.toggle"
                | "mod.remove"
                | "mc.launch"
                | "mc.stop"
                | "workspace.edit"
                | "memory.save"
                | "launcher.invoke" => "mutating",
                "mod.bisect" => "conditional",
                _ => "read_only",
            };
            descriptors.insert(
                command,
                ToolDescriptor {
                    command: command.to_owned(),
                    tool_name: name.clone(),
                    description: description.to_owned(),
                    access_mode,
                },
            );
            parameters.insert(command, schema);
            cmd_to_tool.insert(command.to_owned(), name.clone());
            tool_to_cmd.insert(name.clone(), command.to_owned());
            tools.insert(name, tool);
        }
        let tools_array = Value::Array(tools.into_values().collect());
        let tools_json: Arc<[u8]> = serde_json::to_vec(&tools_array)
            .unwrap_or_else(|_| b"[]".to_vec())
            .into();
        Catalog {
            parameters,
            descriptors: descriptors.into_values().collect(),
            tools: FrozenTools(Arc::new(FrozenToolSet {
                builtin_catalog_version: version,
                encoded: Arc::clone(&tools_json),
                layer1: OnceLock::new(),
                tools_json,
                tools_value: Arc::new(tools_array),
                tool_to_cmd,
                cmd_to_tool,
                extra_parameters: Arc::new(BTreeMap::new()),
                mcp_bindings: Arc::new(BTreeMap::new()),
            })),
        }
    })
}
