//! 从已安装模组 JAR（含 `.jar.disabled`）快速提取展示名、版本、模组 ID 与内嵌图标（Base64 Data URL）。
//!
//! 支持 Fabric（`fabric.mod.json` 单路径或尺寸映射 `icon`）、Quilt（`quilt.mod.json`）、
//! NeoForge / Forge（`META-INF/neoforge.mods.toml`、`META-INF/mods.toml` 的 `logoFile`）、
//! 旧版 Forge（`mcmod.info`）及根目录 `icon.png` / `pack.png` 兜底，单图严格限流 128 KiB 并核验图片魔数。

use std::fs::File;
use std::io::{BufReader, Read, Seek};

use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde_json::Value;
use zip::ZipArchive;

const MAX_META_BYTES: u64 = 256 * 1024;
const MAX_ICON_BYTES: u64 = 128 * 1024;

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
pub(crate) fn extract_mod_display_meta(file: File) -> ModDisplayMeta {
    let Ok(mut archive) = ZipArchive::new(BufReader::new(file)) else {
        return ModDisplayMeta::default();
    };
    let mut meta = parse_fabric(&mut archive)
        .or_else(|| parse_quilt(&mut archive))
        .or_else(|| parse_toml(&mut archive, "META-INF/neoforge.mods.toml"))
        .or_else(|| parse_toml(&mut archive, "META-INF/mods.toml"))
        .or_else(|| parse_legacy(&mut archive))
        .unwrap_or_default();

    if meta.icon_data_url.is_none() {
        for fallback in ["icon.png", "pack.png", "logo.png"] {
            if let Some(url) = read_icon_data_url(&mut archive, fallback) {
                meta.icon_data_url = Some(url);
                break;
            }
        }
    }
    meta
}

fn parse_fabric<R: Read + Seek>(archive: &mut ZipArchive<R>) -> Option<ModDisplayMeta> {
    let val = read_json(archive, "fabric.mod.json")?;
    let mod_id = non_empty_str(&val["id"]);
    let display_name = non_empty_str(&val["name"]);
    let version = non_empty_str(&val["version"]);
    let description = clean_description(&val["description"]);
    let authors = extract_fabric_authors(&val["authors"]);
    let icon_path = pick_icon_path(&val["icon"]);
    let icon_data_url = icon_path.and_then(|p| read_icon_data_url(archive, &p));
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
    let icon_path = pick_icon_path(&loader["metadata"]["icon"]);
    let icon_data_url = icon_path.and_then(|p| read_icon_data_url(archive, &p));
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
    let icon_data_url = logo.and_then(|p| read_icon_data_url(archive, &p));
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
    let logo = non_empty_str(&first["logoFile"]);
    let icon_data_url = logo.and_then(|p| read_icon_data_url(archive, &p));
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
        .filter_map(|(k, v)| {
            let path = non_empty_str(v)?;
            let px = k.parse::<u32>().unwrap_or(0);
            Some((px, path))
        })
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

fn normalize_zip_entry(raw: &str) -> Option<String> {
    let normalized = raw.trim().replace('\\', "/");
    let stripped = normalized.trim_start_matches("./").trim_start_matches('/');
    if stripped.is_empty() || stripped.split('/').any(|seg| seg == "..") {
        return None;
    }
    Some(stripped.to_owned())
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
    let text = read_utf8(archive, name)?;
    serde_json::from_str(&text).ok()
}

fn read_icon_data_url<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    raw_path: &str,
) -> Option<String> {
    let entry_name = normalize_zip_entry(raw_path)?;
    let entry = archive.by_name(&entry_name).ok()?;
    if entry.size() == 0 || entry.size() > MAX_ICON_BYTES {
        return None;
    }
    let mut bytes = Vec::with_capacity(entry.size() as usize);
    entry
        .take(MAX_ICON_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.is_empty() || bytes.len() as u64 > MAX_ICON_BYTES {
        return None;
    }
    let mime = detect_image_mime(&bytes)?;
    Some(format!("data:{mime};base64,{}", STANDARD.encode(&bytes)))
}

fn detect_image_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        Some("image/png")
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else {
        None
    }
}
