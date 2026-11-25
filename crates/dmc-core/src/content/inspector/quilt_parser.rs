//! Quilt JAR 元数据与显式别名版本的解析。

use std::collections::BTreeMap;

use super::{
    array, dependency, jar_paths, json_mod, json_range, meta, read_json, string, AliasVersions,
    QUILT,
};
use crate::traits::ReadOnlyZipIndex;
use crate::types::{LoaderKind, ParsedJarMeta};
use crate::DmcResult;

/// 读取 Quilt 模组、依赖和有效的提供别名。
pub(super) fn parse_quilt(zip: &dyn ReadOnlyZipIndex) -> DmcResult<(ParsedJarMeta, AliasVersions)> {
    let value = read_json(zip, QUILT)?;
    let loader = &value["quilt_loader"];
    let mut module = json_mod(loader, "id", "name")?;
    module.display_name = string(&loader["metadata"]["name"]);
    let mut aliases = BTreeMap::new();
    for item in array(&loader["provides"]) {
        if let Some(id) = string(item).or_else(|| string(&item["id"])) {
            if let Some(value) = item.get("version") {
                let Some(version) = string(value).filter(|s| !s.trim().is_empty()) else {
                    continue;
                };
                aliases.insert(id.clone(), version);
            }
            module.provides.push(id);
        }
    }
    for (field, kind) in [("depends", "depends"), ("breaks", "conflicts")] {
        for entry in array(&loader[field]) {
            if let Some(id) = entry.as_str().or_else(|| entry["id"].as_str()) {
                let kind = if kind == "depends" && entry["optional"].as_bool() == Some(true) {
                    "optional"
                } else {
                    kind
                };
                module
                    .dependencies
                    .push(dependency(id, kind, json_range(&entry["versions"])));
            }
        }
    }
    let mut nested = jar_paths(&loader["jars"], "file");
    nested.extend(jar_paths(&value["jars"], "file"));
    Ok((meta(zip, LoaderKind::Quilt, vec![module], nested), aliases))
}
