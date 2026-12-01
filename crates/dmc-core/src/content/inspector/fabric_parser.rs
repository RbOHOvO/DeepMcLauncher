//! 从 fabric.mod.json 提取客户端模组能力、依赖及嵌套 JAR 路径，供体检图索引。

use serde_json::Value;

use super::{array, dependency, jar_paths, json_mod, json_range, meta, read_json, FABRIC};
use crate::traits::ReadOnlyZipIndex;
use crate::types::{LoaderKind, ParsedJarMeta};
use crate::DmcResult;

pub(super) fn parse_fabric(zip: &dyn ReadOnlyZipIndex) -> DmcResult<ParsedJarMeta> {
    let value = read_json(zip, FABRIC)?;
    let mut module = json_mod(&value, "id", "name")?;
    module.provides = array(&value["provides"])
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    // 仅服务端生效的 Fabric 模组在桌面客户端不会加载，不对其施加客户端前置约束。
    let server_only = value["environment"]
        .as_str()
        .is_some_and(|env| env.trim().eq_ignore_ascii_case("server"));
    if !server_only {
        for (field, kind) in [
            ("depends", "depends"),
            ("recommends", "optional"),
            ("suggests", "optional"),
            ("breaks", "conflicts"),
            ("conflicts", "conflicts"),
        ] {
            if let Some(entries) = value[field].as_object() {
                module.dependencies.extend(
                    entries
                        .iter()
                        .map(|(target, range)| dependency(target, kind, json_range(range))),
                );
            }
        }
    }
    Ok(meta(
        zip,
        LoaderKind::Fabric,
        vec![module],
        jar_paths(&value["jars"], "file"),
    ))
}
