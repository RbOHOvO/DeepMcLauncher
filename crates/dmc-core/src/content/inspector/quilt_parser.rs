//! Quilt JAR 元数据、显式别名版本、任选前置数组（OR）与 `unless` 条件豁免解析。

use std::collections::BTreeMap;

use serde_json::Value;

use super::{
    array, dependency, jar_paths, json_mod, json_range, meta, read_json, string,
    DescriptorMetadata, QUILT,
};
use crate::traits::ReadOnlyZipIndex;
use crate::types::{LoaderKind, ParsedJarMeta, ParsedModDependency};
use crate::DmcResult;

/// 剥离 Quilt 规范允许的可选 Maven 分组前缀（如 `org.quiltmc:quilt_base` -> `quilt_base`）。
fn strip_quilt_group(raw: &str) -> &str {
    raw.rsplit_once(':').map_or(raw, |(_, id)| id).trim()
}

/// Preserve every accepted predicate when the same waiver ID occurs in several alternatives.
fn collect_unless(value: &Value, out: &mut BTreeMap<String, Vec<String>>) {
    if let Some(items) = value.as_array() {
        for item in items {
            collect_unless(item, out);
        }
    } else if let Some(id) = value.as_str().or_else(|| value["id"].as_str()) {
        let id = strip_quilt_group(id);
        if !id.is_empty() {
            out.entry(id.to_owned())
                .or_default()
                .push(json_range(&value["versions"]));
        }
    }
}

struct Entry {
    id: String,
    range: String,
    optional: bool,
    unless: BTreeMap<String, Vec<String>>,
}

fn parse_single_entry(entry: &Value) -> Option<Entry> {
    let raw_id = entry.as_str().or_else(|| entry["id"].as_str())?;
    let id = strip_quilt_group(raw_id);
    if id.is_empty() {
        return None;
    }
    let mut unless = BTreeMap::new();
    collect_unless(&entry["unless"], &mut unless);
    Some(Entry {
        id: id.to_owned(),
        range: json_range(&entry["versions"]),
        optional: entry["optional"].as_bool() == Some(true),
        unless,
    })
}

/// 读取 Quilt 模组、依赖（含 OR 任选数组与 `unless`）和有效的提供别名。
pub(super) fn parse_quilt(
    zip: &dyn ReadOnlyZipIndex,
) -> DmcResult<(ParsedJarMeta, DescriptorMetadata)> {
    let value = read_json(zip, QUILT)?;
    let loader = &value["quilt_loader"];
    let mut module = json_mod(loader, "id", "name")?;
    module.display_name = string(&loader["metadata"]["name"]);
    let mut metadata = DescriptorMetadata::default();
    for item in array(&loader["provides"]) {
        if let Some(raw_id) = string(item).or_else(|| string(&item["id"])) {
            let id = strip_quilt_group(&raw_id).to_owned();
            if id.is_empty() {
                continue;
            }
            if let Some(version_val) = item.get("version") {
                let Some(version) = string(version_val).filter(|s| !s.trim().is_empty()) else {
                    continue;
                };
                metadata.alias_versions.insert(id.clone(), version);
            }
            module.provides.push(id);
        }
    }
    let server_only = value["minecraft"]["environment"]
        .as_str()
        .or_else(|| loader["environment"].as_str())
        .is_some_and(|env| env.trim().eq_ignore_ascii_case("dedicated_server"));
    if !server_only {
        for (field, base_kind) in [("depends", "depends"), ("breaks", "conflicts")] {
            for entry in array(&loader[field]) {
                // Quilt `depends` 支持嵌套数组表示“满足其中任一即可（OR 任选前置）”。
                if let Some(or_items) = entry.as_array() {
                    if base_kind != "depends" {
                        continue;
                    }
                    let parsed: Vec<_> = or_items.iter().filter_map(parse_single_entry).collect();
                    let Some(first) = parsed.first() else {
                        continue;
                    };
                    let any_optional = parsed.iter().any(|e| e.optional);
                    let mut unless_ranges = BTreeMap::<String, Vec<String>>::new();
                    for entry in &parsed {
                        for (id, ranges) in &entry.unless {
                            unless_ranges
                                .entry(id.clone())
                                .or_default()
                                .extend_from_slice(ranges);
                        }
                    }
                    let ranges: BTreeMap<_, _> = parsed
                        .iter()
                        .skip(1)
                        .filter(|e| e.id != first.id)
                        .map(|e| (e.id.clone(), e.range.clone()))
                        .collect();
                    let alternatives = ranges.keys().cloned().collect();
                    metadata
                        .alternative_ranges
                        .insert(module.dependencies.len(), ranges);
                    module.dependencies.push(ParsedModDependency {
                        target_mod_id: first.id.clone(),
                        kind: if any_optional { "optional" } else { "depends" }.to_owned(),
                        version_range: first.range.clone(),
                        alternatives,
                        unless: unless_ranges.keys().cloned().collect(),
                        unless_ranges,
                    });
                    continue;
                }
                if let Some(Entry {
                    id,
                    range,
                    optional,
                    unless,
                }) = parse_single_entry(entry)
                {
                    let kind = if base_kind == "depends" && optional {
                        "optional"
                    } else {
                        base_kind
                    };
                    let mut dep = dependency(&id, kind, range);
                    dep.unless = unless.keys().cloned().collect();
                    dep.unless_ranges = unless;
                    module.dependencies.push(dep);
                }
            }
        }
    }
    let mut nested = jar_paths(&loader["jars"], "file");
    nested.extend(jar_paths(&value["jars"], "file"));
    Ok((meta(zip, LoaderKind::Quilt, vec![module], nested), metadata))
}
