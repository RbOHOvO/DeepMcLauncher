//! 从已安装模组 JAR（含 `.jar.disabled`）快速提取展示名、版本、模组 ID 与内嵌图标。
//!
//! 支持 Fabric、Quilt、NeoForge / Forge、旧版 Forge（`mcmod.info`）以及双加载器合并；
//! 声明路径回退、根目录/资源目录兜底与套娃包装 JAR 扫描由同级 `mod_meta_icon.rs` 提供。

#[path = "mod_meta_icon.rs"]
mod icon;

use std::io::{BufReader, Read, Seek};

use serde_json::Value;
use zip::ZipArchive;

use icon::{extract_nested_wrapper_meta, find_fallback_icon, resolve_declared_icon};

const MAX_META_BYTES: u64 = 256 * 1024;

/// 面向模组管理列表展示的轻量 JAR 展示元信息。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ModDisplayMeta {
    pub(crate) mod_id: Option<String>,
    pub(crate) display_name: Option<String>,
    pub(crate) version: Option<String>,
    pub(crate) description: Option<String>,
    pub(crate) authors: Vec<String>,
    pub(crate) icon_data_url: Option<String>,
}

/// 从已打开的模组 JAR 文件中尽力提取展示名、版本、模组 ID 与内嵌图标；损坏或非标准 JAR 静默返回空字段。
pub(crate) fn extract_mod_display_meta<R: Read + Seek>(reader: R) -> ModDisplayMeta {
    let Ok(mut archive) = ZipArchive::new(BufReader::new(reader)) else {
        return ModDisplayMeta::default();
    };
    extract_from_archive(&mut archive, true)
}

pub(super) fn extract_from_archive<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    allow_nested: bool,
) -> ModDisplayMeta {
    let parsed = [
        parse_fabric(archive),
        parse_quilt(archive),
        parse_toml(archive, "META-INF/neoforge.mods.toml"),
        parse_toml(archive, "META-INF/mods.toml"),
        parse_legacy(archive),
    ];
    let mut meta = ModDisplayMeta::default();
    for entry in parsed.into_iter().flatten() {
        merge_meta(&mut meta, entry);
    }

    if allow_nested && meta.mod_id.is_none() {
        if let Some(nested) = extract_nested_wrapper_meta(archive) {
            merge_meta(&mut meta, nested);
        }
    }

    if meta.icon_data_url.is_none() {
        meta.icon_data_url = find_fallback_icon(archive, meta.mod_id.as_deref());
    }
    meta
}

fn merge_meta(dst: &mut ModDisplayMeta, src: ModDisplayMeta) {
    if dst.mod_id.is_none() {
        dst.mod_id = src.mod_id;
    }
    if dst.display_name.is_none() {
        dst.display_name = src.display_name;
    }
    if dst.version.is_none() {
        dst.version = src.version;
    }
    if dst.description.is_none() {
        dst.description = src.description;
    }
    if dst.authors.is_empty() {
        dst.authors = src.authors;
    }
    if dst.icon_data_url.is_none() {
        dst.icon_data_url = src.icon_data_url;
    }
}

fn parse_fabric<R: Read + Seek>(archive: &mut ZipArchive<R>) -> Option<ModDisplayMeta> {
    let val = read_json(archive, "fabric.mod.json")?;
    let mod_id = non_empty_str(&val["id"]);
    let display_name = non_empty_str(&val["name"]);
    let version = non_empty_str(&val["version"]);
    let description = clean_description(&val["description"]);
    let authors = extract_fabric_authors(&val["authors"]);
    let icon_data_url = pick_icon_path(&val["icon"])
        .and_then(|p| resolve_declared_icon(archive, &p, mod_id.as_deref()));
    Some(ModDisplayMeta {
        mod_id,
        display_name,
        version,
        description,
        authors,
        icon_data_url,
    })
}

fn parse_quilt<R: Read + Seek>(archive: &mut ZipArchive<R>) -> Option<ModDisplayMeta> {
    let val = read_json(archive, "quilt.mod.json")?;
    let loader = &val["quilt_loader"];
    let mod_id = non_empty_str(&loader["id"]);
    let display_name = non_empty_str(&loader["metadata"]["name"]);
    let version = non_empty_str(&loader["version"]);
    let description = clean_description(&loader["metadata"]["description"]);
    let authors = loader["metadata"]["contributors"]
        .as_object()
        .map(|obj| obj.keys().take(3).cloned().collect())
        .unwrap_or_default();
    let icon_data_url = pick_icon_path(&loader["metadata"]["icon"])
        .and_then(|p| resolve_declared_icon(archive, &p, mod_id.as_deref()));
    Some(ModDisplayMeta {
        mod_id,
        display_name,
        version,
        description,
        authors,
        icon_data_url,
    })
}

fn parse_toml<R: Read + Seek>(archive: &mut ZipArchive<R>, path: &str) -> Option<ModDisplayMeta> {
    let text = read_utf8(archive, path)?;
    let doc: Value = toml::from_str(&text).ok()?;
    let first = doc["mods"].as_array()?.first()?;
    let mod_id = non_empty_str(&first["modId"]);
    let display_name = non_empty_str(&first["displayName"]);
    let raw_version = non_empty_str(&first["version"]);
    let version = match raw_version.as_deref() {
        Some("${file.jarVersion}") => read_manifest_version(archive),
        _ => raw_version,
    };
    let description = clean_description(&first["description"]);
    let authors = non_empty_str(&first["authors"])
        .map(|raw| {
            raw.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .take(3)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let logo = non_empty_str(&first["logoFile"]).or_else(|| non_empty_str(&doc["logoFile"]));
    let icon_data_url = logo.and_then(|p| resolve_declared_icon(archive, &p, mod_id.as_deref()));
    Some(ModDisplayMeta {
        mod_id,
        display_name,
        version,
        description,
        authors,
        icon_data_url,
    })
}

fn parse_legacy<R: Read + Seek>(archive: &mut ZipArchive<R>) -> Option<ModDisplayMeta> {
    let val = read_json(archive, "mcmod.info")?;
    let first = val
        .as_array()
        .or_else(|| val["modList"].as_array())?
        .first()?;
    let mod_id = non_empty_str(&first["modid"]);
    let display_name = non_empty_str(&first["name"]);
    let version = non_empty_str(&first["version"]);
    let description = clean_description(&first["description"]);
    let authors = first["authorList"]
        .as_array()
        .map(|arr| arr.iter().filter_map(non_empty_str).take(3).collect())
        .unwrap_or_default();
    let icon_data_url = non_empty_str(&first["logoFile"])
        .and_then(|p| resolve_declared_icon(archive, &p, mod_id.as_deref()));
    Some(ModDisplayMeta {
        mod_id,
        display_name,
        version,
        description,
        authors,
        icon_data_url,
    })
}

fn clean_description(val: &Value) -> Option<String> {
    let raw = non_empty_str(val)?;
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    let mut chars = collapsed.chars();
    let head: String = chars.by_ref().take(180).collect();
    Some(if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    })
}

fn extract_fabric_authors(val: &Value) -> Vec<String> {
    val.as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|item| non_empty_str(item).or_else(|| non_empty_str(&item["name"])))
                .take(3)
                .collect()
        })
        .unwrap_or_default()
}

fn read_manifest_version<R: Read + Seek>(archive: &mut ZipArchive<R>) -> Option<String> {
    let text = read_utf8(archive, "META-INF/MANIFEST.MF")?;
    let mut lines = text.lines().take_while(|l| !l.is_empty());
    let first = lines.find_map(|line| {
        let (k, v) = line.split_once(": ")?;
        k.eq_ignore_ascii_case("Implementation-Version")
            .then_some(v)
    })?;
    let combined: String = std::iter::once(first)
        .chain(lines.map_while(|l| l.strip_prefix(' ')))
        .collect();
    let trimmed = combined.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn pick_icon_path(value: &Value) -> Option<String> {
    if let Some(s) = non_empty_str(value) {
        return Some(s);
    }
    let map = value.as_object()?;
    let mut sized: Vec<(u32, String)> = map
        .iter()
        .filter_map(|(k, v)| Some((k.parse::<u32>().unwrap_or(0), non_empty_str(v)?)))
        .collect();
    sized.sort_by_key(|(px, _)| *px);
    sized
        .iter()
        .rfind(|(px, _)| *px <= 256)
        .or_else(|| sized.first())
        .map(|(_, path)| path.clone())
}

fn non_empty_str(val: &Value) -> Option<String> {
    val.as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn read_utf8<R: Read + Seek>(archive: &mut ZipArchive<R>, name: &str) -> Option<String> {
    let entry = archive.by_name(name).ok()?;
    if entry.size() > MAX_META_BYTES {
        return None;
    }
    let mut buf = Vec::with_capacity(entry.size().min(MAX_META_BYTES) as usize);
    entry.take(MAX_META_BYTES + 1).read_to_end(&mut buf).ok()?;
    if buf.len() as u64 > MAX_META_BYTES {
        return None;
    }
    let clean = buf.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&buf);
    String::from_utf8(clean.to_vec()).ok()
}

fn read_json<R: Read + Seek>(archive: &mut ZipArchive<R>, name: &str) -> Option<Value> {
    serde_json::from_str(&read_utf8(archive, name)?).ok()
}

#[cfg(test)]
#[path = "mod_meta_tests.rs"]
mod tests;
