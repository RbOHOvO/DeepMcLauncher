//! MCBBS / PCL (`mcbbs.packmeta`) 与 MultiMC / Prism (`mmc-pack.json`) 整合包清单解析器。

use std::io::{Read, Seek};

use serde_json::Value;
use zip::ZipArchive;

use super::extract::{count_override_entries, validate_pack_rel_path};
use super::parsers::{is_safe_https_url, non_empty, read_entry_utf8};
use super::{ModpackFormat, ModpackPreview, ModpackRemoteFile, ParsedModpack};
use crate::error::{DmcError, DmcResult};
use crate::storage::locks::validate_version_segment;
use crate::types::LoaderKind;

pub(super) fn parse_mcbbs<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    root_prefix: &str,
    text: &str,
    fallback_name: &str,
) -> DmcResult<ParsedModpack> {
    let doc: Value = serde_json::from_str(text)
        .map_err(|_| DmcError::invalid_params("mcbbs.packmeta 格式损坏。"))?;
    let addons = doc["addons"]
        .as_array()
        .ok_or_else(|| DmcError::invalid_params("mcbbs.packmeta 缺少 addons 字段。"))?;
    let mut mc_version = String::new();
    let mut loader = LoaderKind::Vanilla;
    let mut loader_version = String::new();
    for addon in addons {
        let Some(id) = non_empty(&addon["id"]) else {
            continue;
        };
        let Some(ver) = non_empty(&addon["version"]) else {
            continue;
        };
        match id.to_ascii_lowercase().as_str() {
            "game" | "minecraft" => mc_version = ver,
            "fabric" => {
                loader = LoaderKind::Fabric;
                loader_version = ver;
            }
            "neoforge" => {
                loader = LoaderKind::NeoForge;
                loader_version = ver;
            }
            "forge" => {
                loader = LoaderKind::Forge;
                loader_version = ver;
            }
            "quilt" => {
                loader = LoaderKind::Quilt;
                loader_version = ver;
            }
            _ => {}
        }
    }
    if mc_version.is_empty() {
        return Err(DmcError::invalid_params(
            "mcbbs.packmeta 未声明 Minecraft 版本。",
        ));
    }
    validate_version_segment(&mc_version)?;
    if !loader_version.is_empty() {
        validate_version_segment(&loader_version)?;
    }

    let mut remote_files = Vec::new();
    let mut skipped_curseforge_files = 0usize;
    if let Some(files) = doc["files"].as_array() {
        for entry in files {
            if entry["type"].as_str() == Some("curse") {
                skipped_curseforge_files += 1;
                continue;
            }
            if let (Some(raw_path), Some(url)) =
                (non_empty(&entry["path"]), non_empty(&entry["url"]))
            {
                if is_safe_https_url(&url) {
                    let rel_path = validate_pack_rel_path(&raw_path)?;
                    let sha1 = non_empty(&entry["hash"]).map(|s| s.to_ascii_lowercase());
                    remote_files.push(ModpackRemoteFile {
                        rel_path,
                        urls: vec![url],
                        file_size: None,
                        sha1,
                        sha512: None,
                    });
                }
            }
        }
    }

    let override_prefixes = vec![
        format!("{root_prefix}overrides/"),
        format!("{root_prefix}.minecraft/"),
    ];
    let override_file_count = count_override_entries(archive, &override_prefixes);

    Ok(ParsedModpack {
        preview: ModpackPreview {
            format: ModpackFormat::Mcbbs,
            name: non_empty(&doc["name"]).unwrap_or_else(|| fallback_name.to_owned()),
            version: non_empty(&doc["version"]),
            summary: non_empty(&doc["description"]),
            author: non_empty(&doc["author"]),
            mc_version,
            loader,
            loader_version,
            remote_file_count: remote_files.len(),
            override_file_count,
            skipped_curseforge_files,
        },
        root_prefix: root_prefix.to_owned(),
        override_prefixes,
        remote_files,
    })
}

pub(super) fn parse_multimc<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    root_prefix: &str,
    text: &str,
    fallback_name: &str,
) -> DmcResult<ParsedModpack> {
    let doc: Value = serde_json::from_str(text)
        .map_err(|_| DmcError::invalid_params("mmc-pack.json 格式损坏。"))?;
    let components = doc["components"]
        .as_array()
        .ok_or_else(|| DmcError::invalid_params("mmc-pack.json 缺少 components 字段。"))?;
    let mut mc_version = String::new();
    let mut loader = LoaderKind::Vanilla;
    let mut loader_version = String::new();
    for comp in components {
        let Some(uid) = non_empty(&comp["uid"]) else {
            continue;
        };
        let Some(ver) = non_empty(&comp["version"]) else {
            continue;
        };
        match uid.as_str() {
            "net.minecraft" => mc_version = ver,
            "net.fabricmc.fabric-loader" => {
                loader = LoaderKind::Fabric;
                loader_version = ver;
            }
            "net.neoforged" => {
                loader = LoaderKind::NeoForge;
                loader_version = ver;
            }
            "net.minecraftforge" => {
                loader = LoaderKind::Forge;
                loader_version = ver;
            }
            "org.quiltmc.quilt-loader" => {
                loader = LoaderKind::Quilt;
                loader_version = ver;
            }
            _ => {}
        }
    }
    if mc_version.is_empty() {
        return Err(DmcError::invalid_params(
            "mmc-pack.json 未声明 Minecraft 版本。",
        ));
    }
    validate_version_segment(&mc_version)?;
    if !loader_version.is_empty() {
        validate_version_segment(&loader_version)?;
    }

    let cfg_name =
        read_entry_utf8(archive, &format!("{root_prefix}instance.cfg"))?.and_then(|cfg| {
            cfg.lines().find_map(|line| {
                line.strip_prefix("name=")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
            })
        });
    let override_prefixes = vec![
        format!("{root_prefix}.minecraft/"),
        format!("{root_prefix}minecraft/"),
    ];
    let override_file_count = count_override_entries(archive, &override_prefixes);

    Ok(ParsedModpack {
        preview: ModpackPreview {
            format: ModpackFormat::Multimc,
            name: cfg_name.unwrap_or_else(|| fallback_name.to_owned()),
            version: None,
            summary: None,
            author: None,
            mc_version,
            loader,
            loader_version,
            remote_file_count: 0,
            override_file_count,
            skipped_curseforge_files: 0,
        },
        root_prefix: root_prefix.to_owned(),
        override_prefixes,
        remote_files: Vec::new(),
    })
}
