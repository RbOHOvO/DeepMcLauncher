//! 解析 Forge 与 NeoForge 共用的 TOML 依赖、JarJar 清单以及旧版 mcmod.info。
//! 版本占位符从清单主节解析，加载顺序和依赖类型分别入图。

use serde_json::Value;

use super::{
    array, dependency, invalid_metadata, jar_paths, json_mod, meta, read_json, FORGE, LEGACY,
    MAX_DESCRIPTOR_BYTES, NEOFORGE,
};
use crate::traits::ReadOnlyZipIndex;
use crate::types::{LoaderKind, ParsedJarMeta, ParsedModInfo};
use crate::DmcResult;

const JARJAR: &str = "META-INF/jarjar/metadata.json";

pub(super) fn parse_neoforge(zip: &dyn ReadOnlyZipIndex) -> DmcResult<ParsedJarMeta> {
    parse_toml(zip, LoaderKind::NeoForge, NEOFORGE)
}

pub(super) fn parse_forge(zip: &dyn ReadOnlyZipIndex) -> DmcResult<ParsedJarMeta> {
    if zip.contains_entry(FORGE) {
        return parse_toml(zip, LoaderKind::Forge, FORGE);
    }
    let value = read_json(zip, LEGACY)?;
    let list = value
        .as_array()
        .or_else(|| value["modList"].as_array())
        .ok_or_else(|| invalid_metadata(LEGACY))?;
    let mut mods = Vec::new();
    for entry in list {
        let mut module = json_mod(entry, "modid", "name")?;
        for (field, kind) in [("requiredMods", "depends"), ("dependencies", "optional")] {
            for entry in array(&entry[field]).filter_map(Value::as_str) {
                let (id, range) = entry.split_once('@').unwrap_or((entry, "*"));
                module
                    .dependencies
                    .push(dependency(id, kind, range.to_owned()));
            }
        }
        mods.push(module);
    }
    Ok(meta(zip, LoaderKind::Forge, mods, jarjar_paths(zip)?))
}

fn parse_toml(
    zip: &dyn ReadOnlyZipIndex,
    loader: LoaderKind,
    path: &str,
) -> DmcResult<ParsedJarMeta> {
    const MANIFEST_VERSION: &str = "${file.jarVersion}";
    let bytes = zip.read_entry_bytes(path, MAX_DESCRIPTOR_BYTES)?;
    let text = std::str::from_utf8(&bytes).map_err(|_| invalid_metadata(path))?;
    let descriptor: Value = toml::from_str(text).map_err(|_| invalid_metadata(path))?;
    let entries = descriptor["mods"]
        .as_array()
        .ok_or_else(|| invalid_metadata(path))?;
    let manifest = entries
        .iter()
        .any(|entry| entry["version"].as_str() == Some(MANIFEST_VERSION))
        .then(|| manifest_version(zip))
        .transpose()?
        .flatten();
    let mut mods = Vec::with_capacity(entries.len());
    for entry in entries {
        let mut module = json_mod(entry, "modId", "displayName")?;
        module.version = match entry["version"].as_str() {
            Some(MANIFEST_VERSION) => manifest.as_deref().unwrap_or("0.0NONE"),
            Some(version) => version,
            None => "1",
        }
        .into();
        if let Some(dependencies) = dependencies_for(&descriptor, &module.mod_id) {
            for edge in array(dependencies) {
                append_client_dependency(&mut module, edge, loader, path)?;
            }
        }
        mods.push(module);
    }
    Ok(meta(zip, loader, mods, jarjar_paths(zip)?))
}

fn manifest_version(zip: &dyn ReadOnlyZipIndex) -> DmcResult<Option<String>> {
    const MANIFEST: &str = "META-INF/MANIFEST.MF";
    if !zip.contains_entry(MANIFEST) {
        return Ok(None);
    }
    let bytes = zip.read_entry_bytes(MANIFEST, MAX_DESCRIPTOR_BYTES)?;
    let text = String::from_utf8_lossy(&bytes);
    let mut headers = text.lines().take_while(|line| !line.is_empty());
    let field = headers.find_map(|line| {
        let (key, value) = line.split_once(": ")?;
        key.eq_ignore_ascii_case("Implementation-Version")
            .then_some(value)
    });
    Ok(field.map(|value| {
        std::iter::once(value)
            .chain(headers.map_while(|line| line.strip_prefix(' ')))
            .collect()
    }))
}

fn dependencies_for<'a>(descriptor: &'a Value, mod_id: &str) -> Option<&'a Value> {
    let entries = descriptor["dependencies"].as_object()?;
    entries.get(mod_id).or_else(|| {
        entries
            .iter()
            .find(|(id, _)| id.eq_ignore_ascii_case(mod_id))
            .map(|(_, value)| value)
    })
}

/// 先确认客户端生效范围，再分别记录版本要求和可选的加载顺序。
fn append_client_dependency(
    module: &mut ParsedModInfo,
    edge: &Value,
    loader: LoaderKind,
    path: &str,
) -> DmcResult<()> {
    if edge["side"]
        .as_str()
        .is_some_and(|s| s.trim().eq_ignore_ascii_case("server"))
    {
        return Ok(());
    }
    let id = edge["modId"]
        .as_str()
        .ok_or_else(|| invalid_metadata(path))?;
    let order = match edge["ordering"].as_str().map(str::trim) {
        Some(s) if s.eq_ignore_ascii_case("before") => Some("ordering:before"),
        Some(s) if s.eq_ignore_ascii_case("after") => Some("ordering:after"),
        _ => None,
    };
    let kind = match edge["type"].as_str().map(str::trim) {
        // NeoForge 的 optional 与 discouraged 均为非阻断软依赖，不视为硬性必选或冲突。
        Some(t) if t.eq_ignore_ascii_case("optional") || t.eq_ignore_ascii_case("discouraged") => {
            "optional"
        }
        Some(t) if t.eq_ignore_ascii_case("incompatible") => "conflicts",
        Some(t) if t.eq_ignore_ascii_case("required") => "depends",
        _ if edge["mandatory"].as_bool() == Some(false) => "optional",
        // Forge 旧格式 mods.toml 中仅写加载顺序而省略 mandatory 的条目视为可选排序约束。
        None if loader == LoaderKind::Forge
            && edge.get("mandatory").is_none()
            && order.is_some() =>
        {
            "optional"
        }
        _ => "depends",
    };
    let range = edge["versionRange"].as_str().unwrap_or("*");
    module.dependencies.push(dependency(id, kind, range.into()));
    if let Some(order) = order {
        module
            .dependencies
            .push(dependency(id, order, range.into()));
    }
    Ok(())
}

fn jarjar_paths(zip: &dyn ReadOnlyZipIndex) -> DmcResult<Vec<String>> {
    if zip.contains_entry(JARJAR) {
        Ok(jar_paths(&read_json(zip, JARJAR)?["jars"], "path"))
    } else {
        Ok(Vec::new())
    }
}
