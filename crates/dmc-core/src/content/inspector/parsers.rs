//! 嗅探加载器描述文件，将模组身份、能力别名、依赖和套娃清单转为共享类型。

use std::collections::BTreeMap;

use serde_json::Value;

use crate::error::{DmcError, DmcResult};
use crate::traits::{JarMetaParser, ReadOnlyZipIndex};
use crate::types::{LoaderKind, ParsedJarMeta, ParsedModDependency, ParsedModInfo};

use super::MAX_DESCRIPTOR_BYTES;

const FABRIC: &str = "fabric.mod.json";
const QUILT: &str = "quilt.mod.json";
const NEOFORGE: &str = "META-INF/neoforge.mods.toml";
const FORGE: &str = "META-INF/mods.toml";
const LEGACY: &str = "mcmod.info";
const JARJAR: &str = "META-INF/jarjar/metadata.json";

/// Fabric 的 JSON 描述文件解析器。
pub struct FabricMetaParser;
/// Quilt 的 JSON 描述文件解析器。
pub struct QuiltMetaParser;
/// NeoForge 的 TOML 描述文件解析器。
pub struct NeoForgeMetaParser;
/// Forge 的 TOML 与旧版 JSON 描述文件解析器。
pub struct ForgeMetaParser;

macro_rules! parser {
    ($name:ident, $loader:ident, $parse:expr, $($path:ident),+) => {
        impl JarMetaParser for $name {
            fn loader_kind(&self) -> LoaderKind {
                LoaderKind::$loader
            }

            fn can_parse(&self, zip: &dyn ReadOnlyZipIndex) -> bool {
                $( zip.contains_entry($path) )||+
            }

            fn parse(&self, zip: &dyn ReadOnlyZipIndex) -> DmcResult<ParsedJarMeta> {
                ($parse)(zip)
            }
        }
    };
}

fn parse_quilt_meta(zip: &dyn ReadOnlyZipIndex) -> DmcResult<ParsedJarMeta> {
    parse_quilt(zip).map(|(meta, _)| meta)
}
fn parse_neoforge(zip: &dyn ReadOnlyZipIndex) -> DmcResult<ParsedJarMeta> {
    parse_toml(zip, LoaderKind::NeoForge, NEOFORGE)
}

parser!(FabricMetaParser, Fabric, parse_fabric, FABRIC);
parser!(QuiltMetaParser, Quilt, parse_quilt_meta, QUILT);
parser!(NeoForgeMetaParser, NeoForge, parse_neoforge, NEOFORGE);
parser!(ForgeMetaParser, Forge, parse_forge, FORGE, LEGACY);

/// 对已索引 JAR 的加载器识别与解析结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JarParseOutcome {
    /// 匹配实例加载器的模组元数据。
    Parsed(ParsedJarMeta),
    /// JAR 属于其他加载器。
    WrongLoader {
        /// 描述文件所属加载器。
        detected: LoaderKind,
        /// 已解析的描述文件数据。
        meta: ParsedJarMeta,
    },
    /// 完好 ZIP，但缺少支持的描述文件。
    Unknown,
    /// 描述文件或条目不可读取、格式损坏或超过预算。
    CorruptedJar(DmcError),
}

/// 优先解析实例加载器的描述文件；Quilt 兼容 Fabric，NeoForge 兼容 `META-INF/mods.toml`。
pub fn parse_jar_for_instance_loader(
    zip: &dyn ReadOnlyZipIndex,
    instance_loader: LoaderKind,
) -> JarParseOutcome {
    match parse_with_aliases(zip, instance_loader) {
        Ok((outcome, _)) => outcome,
        Err(error) => JarParseOutcome::CorruptedJar(error),
    }
}

type AliasVersions = BTreeMap<String, String>;

/// 同时保留 Quilt 为别名单独声明的版本。
pub(super) fn parse_with_aliases(
    zip: &dyn ReadOnlyZipIndex,
    loader: LoaderKind,
) -> DmcResult<(JarParseOutcome, AliasVersions)> {
    let parsers: [&dyn JarMetaParser; 4] = [
        &QuiltMetaParser,
        &FabricMetaParser,
        &NeoForgeMetaParser,
        &ForgeMetaParser,
    ];
    let priority = |kind| match (kind, loader) {
        (a, b) if a == b => 0,
        (LoaderKind::Fabric, LoaderKind::Quilt) => 1,
        (LoaderKind::Forge, LoaderKind::NeoForge) if zip.contains_entry(FORGE) => 1,
        _ => 2,
    };
    let Some(parser) = parsers
        .into_iter()
        .filter(|parser| parser.can_parse(zip))
        .min_by_key(|parser| priority(parser.loader_kind()))
    else {
        return Ok((JarParseOutcome::Unknown, BTreeMap::new()));
    };
    let detected = parser.loader_kind();
    let (meta, aliases) = if detected == LoaderKind::Quilt {
        parse_quilt(zip)?
    } else {
        (parser.parse(zip)?, BTreeMap::new())
    };
    let outcome = if priority(detected) < 2 {
        JarParseOutcome::Parsed(meta)
    } else {
        JarParseOutcome::WrongLoader { detected, meta }
    };
    Ok((outcome, aliases))
}

fn parse_fabric(zip: &dyn ReadOnlyZipIndex) -> DmcResult<ParsedJarMeta> {
    let value = read_json(zip, FABRIC)?;
    let mut module = json_mod(&value, "id", "name")?;
    module.provides = array(&value["provides"])
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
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
    Ok(meta(
        zip,
        LoaderKind::Fabric,
        vec![module],
        jar_paths(&value["jars"], "file"),
    ))
}

fn parse_quilt(zip: &dyn ReadOnlyZipIndex) -> DmcResult<(ParsedJarMeta, AliasVersions)> {
    let value = read_json(zip, QUILT)?;
    let loader = &value["quilt_loader"];
    let mut module = json_mod(loader, "id", "name")?;
    module.display_name = string(&loader["metadata"]["name"]);
    let mut aliases = BTreeMap::new();
    for item in array(&loader["provides"]) {
        if let Some(id) = string(item).or_else(|| string(&item["id"])) {
            module.provides.push(id.clone());
            if let Some(version) = string(&item["version"]) {
                aliases.insert(id, version);
            }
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

fn parse_forge(zip: &dyn ReadOnlyZipIndex) -> DmcResult<ParsedJarMeta> {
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
        for edge in array(&descriptor["dependencies"][&module.mod_id]) {
            if edge["side"]
                .as_str()
                .is_some_and(|s| s.trim().eq_ignore_ascii_case("server"))
            {
                continue;
            }
            let id = edge["modId"]
                .as_str()
                .ok_or_else(|| invalid_metadata(path))?;
            let kind = match edge["type"].as_str().map(str::trim) {
                Some(t) if t.eq_ignore_ascii_case("optional") => "optional",
                Some(t)
                    if t.eq_ignore_ascii_case("incompatible")
                        || t.eq_ignore_ascii_case("discouraged") =>
                {
                    "conflicts"
                }
                Some(t) if t.eq_ignore_ascii_case("required") => "depends",
                _ if edge["mandatory"].as_bool() == Some(false) => "optional",
                _ => "depends",
            };
            let range = edge["versionRange"].as_str().unwrap_or("*");
            module.dependencies.push(dependency(id, kind, range.into()));
            let order = match edge["ordering"].as_str().map(str::trim) {
                Some(s) if s.eq_ignore_ascii_case("before") => "ordering:before",
                Some(s) if s.eq_ignore_ascii_case("after") => "ordering:after",
                _ => continue,
            };
            module
                .dependencies
                .push(dependency(id, order, range.into()));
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

fn read_json(zip: &dyn ReadOnlyZipIndex, path: &str) -> DmcResult<Value> {
    let bytes = zip.read_entry_bytes(path, MAX_DESCRIPTOR_BYTES)?;
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
    if let Ok(parsed) = serde_json::from_slice(bytes) {
        return Ok(parsed);
    }
    // 兼容旧描述文件字符串中的未转义 ASCII 控制字符，保留其原始含义。
    let mut escaped = Vec::with_capacity(bytes.len());
    let (mut in_string, mut backslash) = (false, false);
    for &byte in bytes {
        if in_string && byte < 0x20 && !backslash {
            const HEX: &[u8] = b"0123456789abcdef";
            escaped.extend([
                b'\\',
                b'u',
                b'0',
                b'0',
                HEX[(byte >> 4) as usize],
                HEX[(byte & 15) as usize],
            ]);
            continue;
        }
        escaped.push(byte);
        if byte == b'"' && !backslash {
            in_string = !in_string;
        }
        backslash = in_string && byte == b'\\' && !backslash;
    }
    serde_json::from_slice(&escaped).map_err(|_| invalid_metadata(path))
}

fn invalid_metadata(path: &str) -> DmcError {
    DmcError::invalid_params(format!("模组描述文件格式无效（{path}）"))
}

fn array(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

fn string(value: &Value) -> Option<String> {
    value.as_str().map(str::to_owned)
}

fn json_mod(value: &Value, id: &str, name: &str) -> DmcResult<ParsedModInfo> {
    let mod_id = string(&value[id])
        .filter(|id| !id.trim().is_empty())
        .ok_or_else(|| DmcError::invalid_params("模组描述文件缺少模组 ID"))?;
    Ok(ParsedModInfo {
        mod_id,
        version: string(&value["version"]).unwrap_or_default(),
        display_name: string(&value[name]),
        provides: Vec::new(),
        dependencies: Vec::new(),
    })
}

fn json_range(value: &Value) -> String {
    match value {
        Value::String(text) => text.to_owned(),
        Value::Null => "*".to_owned(),
        other => other.to_string(),
    }
}

fn dependency(id: &str, kind: &str, version_range: String) -> ParsedModDependency {
    ParsedModDependency {
        target_mod_id: id.to_owned(),
        kind: kind.to_owned(),
        version_range,
    }
}

fn jar_paths(value: &Value, field: &str) -> Vec<String> {
    array(value)
        .filter_map(|entry| entry.as_str().or_else(|| entry[field].as_str()))
        .map(str::to_owned)
        .collect()
}

fn jarjar_paths(zip: &dyn ReadOnlyZipIndex) -> DmcResult<Vec<String>> {
    if zip.contains_entry(JARJAR) {
        Ok(jar_paths(&read_json(zip, JARJAR)?["jars"], "path"))
    } else {
        Ok(Vec::new())
    }
}

fn meta(
    zip: &dyn ReadOnlyZipIndex,
    loader: LoaderKind,
    mods: Vec<ParsedModInfo>,
    nested_jar_paths: Vec<String>,
) -> ParsedJarMeta {
    ParsedJarMeta {
        loader,
        mods,
        nested_jar_paths,
        top_level_packages: zip.collect_top_level_packages(),
    }
}
