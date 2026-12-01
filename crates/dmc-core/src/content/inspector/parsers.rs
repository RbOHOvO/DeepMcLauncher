//! 按实例加载器选择 JAR 描述文件解析器，并为各解析器提供有界读取与元数据构造。
//! 多加载器 JAR 优先使用原生描述文件，其次才使用兼容格式，以保留加载器特有约束。

#[path = "fabric_parser.rs"]
mod fabric;
#[path = "forge_parser.rs"]
mod forge;
#[path = "quilt_parser.rs"]
mod quilt;
use fabric::parse_fabric;
use forge::{parse_forge, parse_neoforge};
use quilt::parse_quilt;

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

#[derive(Default)]
pub(super) struct DescriptorMetadata {
    pub(super) alias_versions: BTreeMap<String, String>,
    pub(super) alternative_ranges: BTreeMap<usize, BTreeMap<String, String>>,
}

/// 同时保留 Quilt 为别名单独声明的版本。
pub(super) fn parse_with_aliases(
    zip: &dyn ReadOnlyZipIndex,
    loader: LoaderKind,
) -> DmcResult<(JarParseOutcome, DescriptorMetadata)> {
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
        return Ok((JarParseOutcome::Unknown, DescriptorMetadata::default()));
    };
    let detected = parser.loader_kind();
    let (meta, aliases) = if detected == LoaderKind::Quilt {
        parse_quilt(zip)?
    } else {
        (parser.parse(zip)?, DescriptorMetadata::default())
    };
    let outcome = if priority(detected) < 2 {
        JarParseOutcome::Parsed(meta)
    } else {
        JarParseOutcome::WrongLoader { detected, meta }
    };
    Ok((outcome, aliases))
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
        alternatives: Vec::new(),
        unless: Vec::new(),
        unless_ranges: BTreeMap::new(),
    }
}

fn jar_paths(value: &Value, field: &str) -> Vec<String> {
    array(value)
        .filter_map(|entry| entry.as_str().or_else(|| entry[field].as_str()))
        .map(str::to_owned)
        .collect()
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
