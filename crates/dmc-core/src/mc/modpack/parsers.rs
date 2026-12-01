//! 多格式整合包清单解析器：Modrinth `.mrpack`、CurseForge `manifest.json`、MCBBS `mcbbs.packmeta` 与 MultiMC `mmc-pack.json`。

use std::io::{Read, Seek};

use serde_json::Value;
use zip::ZipArchive;

use super::extract::{count_override_entries, validate_pack_rel_path};
use super::parsers_extra::{parse_mcbbs, parse_multimc};
use super::{ModpackFormat, ModpackPreview, ModpackRemoteFile, ParsedModpack};
use crate::error::{DmcError, DmcResult};
use crate::storage::locks::validate_version_segment;
use crate::types::LoaderKind;

const MAX_MANIFEST_BYTES: u64 = 4 * 1024 * 1024;
const MAX_ARCHIVE_SCAN_ENTRIES: usize = 30_000;

/// 探测整合包格式并解析元数据、远端下载项与覆盖目录列表。
pub(super) fn parse_archive<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    fallback_name: &str,
) -> DmcResult<ParsedModpack> {
    if archive.len() > MAX_ARCHIVE_SCAN_ENTRIES {
        return Err(DmcError::invalid_params("整合包内文件条目数超过安全上限。"));
    }
    let root_prefix = detect_root_prefix(archive);
    if let Some(text) = read_entry_utf8(archive, &format!("{root_prefix}modrinth.index.json"))? {
        return parse_modrinth(archive, &root_prefix, &text, fallback_name);
    }
    if let Some(text) = read_entry_utf8(archive, &format!("{root_prefix}mcbbs.packmeta"))? {
        return parse_mcbbs(archive, &root_prefix, &text, fallback_name);
    }
    if let Some(text) = read_entry_utf8(archive, &format!("{root_prefix}manifest.json"))? {
        return parse_curseforge(archive, &root_prefix, &text, fallback_name);
    }
    if let Some(text) = read_entry_utf8(archive, &format!("{root_prefix}mmc-pack.json"))? {
        return parse_multimc(archive, &root_prefix, &text, fallback_name);
    }
    Err(DmcError::invalid_params(
        "未识别的整合包格式：压缩包中未找到 modrinth.index.json、manifest.json、mcbbs.packmeta 或 mmc-pack.json。",
    ))
}

fn parse_modrinth<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    root_prefix: &str,
    text: &str,
    fallback_name: &str,
) -> DmcResult<ParsedModpack> {
    let doc: Value = serde_json::from_str(text)
        .map_err(|_| DmcError::invalid_params("modrinth.index.json 格式损坏。"))?;
    let deps = doc["dependencies"]
        .as_object()
        .ok_or_else(|| DmcError::invalid_params("modrinth.index.json 缺少 dependencies 字段。"))?;
    let mc_version = deps
        .get("minecraft")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| DmcError::invalid_params("整合包未声明 Minecraft 游戏版本。"))?
        .to_owned();
    validate_version_segment(&mc_version)?;

    let (loader, loader_version) = extract_modrinth_loader(deps)?;
    let name = non_empty(&doc["name"]).unwrap_or_else(|| fallback_name.to_owned());
    let version = non_empty(&doc["versionId"]);
    let summary = non_empty(&doc["summary"]);

    let mut remote_files = Vec::new();
    if let Some(files) = doc["files"].as_array() {
        for entry in files {
            if entry["env"]["client"].as_str() == Some("unsupported") {
                continue;
            }
            let raw_path = entry["path"]
                .as_str()
                .ok_or_else(|| DmcError::invalid_params("整合包文件条目缺少 path。"))?;
            let rel_path = validate_pack_rel_path(raw_path)?;
            let urls: Vec<String> = entry["downloads"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::trim)
                        .filter(|u| is_safe_https_url(u))
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            if urls.is_empty() {
                return Err(DmcError::invalid_params(format!(
                    "整合包文件 {rel_path} 缺少有效的 HTTPS 下载地址。"
                )));
            }
            let digest = |key: &str, len| {
                entry["hashes"][key]
                    .as_str()
                    .filter(|s| s.len() == len && s.bytes().all(|b| b.is_ascii_hexdigit()))
                    .map(str::to_ascii_lowercase)
            };
            let sha1 = digest("sha1", 40);
            let sha512 = digest("sha512", 128);
            if sha1.is_none() && sha512.is_none() {
                return Err(DmcError::invalid_params(format!(
                    "整合包文件 {rel_path} 缺少有效的 SHA-512 或 SHA-1 摘要。"
                )));
            }
            let file_size = entry["fileSize"].as_u64();
            remote_files.push(ModpackRemoteFile {
                rel_path,
                urls,
                file_size,
                sha1,
                sha512,
            });
        }
    }

    let override_prefixes = vec![
        format!("{root_prefix}overrides/"),
        format!("{root_prefix}client-overrides/"),
    ];
    let override_file_count = count_override_entries(archive, &override_prefixes);

    Ok(ParsedModpack {
        preview: ModpackPreview {
            format: ModpackFormat::Modrinth,
            name,
            version,
            summary,
            author: None,
            mc_version,
            loader,
            loader_version,
            remote_file_count: remote_files.len(),
            override_file_count,
            skipped_curseforge_files: 0,
        },
        root_prefix: root_prefix.to_owned(),
        override_prefixes,
        remote_files,
    })
}

fn parse_curseforge<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    root_prefix: &str,
    text: &str,
    fallback_name: &str,
) -> DmcResult<ParsedModpack> {
    let doc: Value = serde_json::from_str(text)
        .map_err(|_| DmcError::invalid_params("CurseForge manifest.json 格式损坏。"))?;
    let mc_version = non_empty(&doc["minecraft"]["version"])
        .ok_or_else(|| DmcError::invalid_params("CurseForge 清单缺少 minecraft.version。"))?;
    validate_version_segment(&mc_version)?;

    let mut loader = LoaderKind::Vanilla;
    let mut loader_version = String::new();
    if let Some(loaders) = doc["minecraft"]["modLoaders"].as_array() {
        let primary = loaders
            .iter()
            .find(|l| l["primary"].as_bool() == Some(true))
            .or_else(|| loaders.first());
        if let Some(id) = primary.and_then(|l| non_empty(&l["id"])) {
            let parsed = parse_loader_id_str(&id)?;
            loader = parsed.0;
            loader_version = parsed.1;
        }
    }

    let overrides_name = non_empty(&doc["overrides"]).unwrap_or_else(|| "overrides".to_owned());
    let clean_override = overrides_name.trim_matches('/').to_owned();
    let override_prefixes = if clean_override.is_empty() {
        Vec::new()
    } else {
        vec![format!("{root_prefix}{clean_override}/")]
    };
    let override_file_count = count_override_entries(archive, &override_prefixes);
    let skipped_curseforge_files = doc["files"].as_array().map(Vec::len).unwrap_or(0);

    Ok(ParsedModpack {
        preview: ModpackPreview {
            format: ModpackFormat::Curseforge,
            name: non_empty(&doc["name"]).unwrap_or_else(|| fallback_name.to_owned()),
            version: non_empty(&doc["version"]),
            summary: None,
            author: non_empty(&doc["author"]),
            mc_version,
            loader,
            loader_version,
            remote_file_count: 0,
            override_file_count,
            skipped_curseforge_files,
        },
        root_prefix: root_prefix.to_owned(),
        override_prefixes,
        remote_files: Vec::new(),
    })
}

fn extract_modrinth_loader(
    deps: &serde_json::Map<String, Value>,
) -> DmcResult<(LoaderKind, String)> {
    for (key, kind) in [
        ("fabric-loader", LoaderKind::Fabric),
        ("neoforge", LoaderKind::NeoForge),
        ("forge", LoaderKind::Forge),
        ("quilt-loader", LoaderKind::Quilt),
    ] {
        if let Some(ver) = deps.get(key).and_then(Value::as_str).map(str::trim) {
            if !ver.is_empty() {
                validate_version_segment(ver)?;
                return Ok((kind, ver.to_owned()));
            }
        }
    }
    Ok((LoaderKind::Vanilla, String::new()))
}

fn parse_loader_id_str(raw: &str) -> DmcResult<(LoaderKind, String)> {
    let lower = raw.to_ascii_lowercase();
    for (prefix, kind) in [
        ("fabric-", LoaderKind::Fabric),
        ("neoforge-", LoaderKind::NeoForge),
        ("forge-", LoaderKind::Forge),
        ("quilt-", LoaderKind::Quilt),
    ] {
        if lower.starts_with(prefix) {
            let ver = raw[prefix.len()..].trim();
            if !ver.is_empty() {
                validate_version_segment(ver)?;
                return Ok((kind, ver.to_owned()));
            }
        }
    }
    Ok((LoaderKind::Vanilla, String::new()))
}

fn detect_root_prefix<R: Read + Seek>(archive: &mut ZipArchive<R>) -> String {
    let manifests = [
        "modrinth.index.json",
        "mcbbs.packmeta",
        "manifest.json",
        "mmc-pack.json",
    ];
    for name in manifests {
        if archive.index_for_name(name).is_some() {
            return String::new();
        }
    }
    for idx in 0..archive.len() {
        let Ok(file) = archive.by_index(idx) else {
            continue;
        };
        let norm = file.name().replace('\\', "/");
        if let Some((first, rest)) = norm.split_once('/') {
            if !first.is_empty() && first != "__MACOSX" && manifests.contains(&rest) {
                return format!("{first}/");
            }
        }
    }
    String::new()
}

pub(super) fn read_entry_utf8<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    name: &str,
) -> DmcResult<Option<String>> {
    let entry = match archive.by_name(name) {
        Ok(f) => f,
        Err(zip::result::ZipError::FileNotFound) => return Ok(None),
        Err(err) => {
            return Err(DmcError::invalid_params(format!(
                "读取整合包清单失败：{err}"
            )))
        }
    };
    if entry.size() > MAX_MANIFEST_BYTES {
        return Err(DmcError::invalid_params("整合包清单文件体积超过安全上限。"));
    }
    let mut buf = Vec::with_capacity(entry.size() as usize);
    entry.take(MAX_MANIFEST_BYTES + 1).read_to_end(&mut buf)?;
    if buf.len() as u64 > MAX_MANIFEST_BYTES {
        return Err(DmcError::invalid_params("整合包清单解压体积超过安全上限。"));
    }
    let clean = buf.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&buf);
    String::from_utf8(clean.to_vec())
        .map(Some)
        .map_err(|_| DmcError::invalid_params("整合包清单 UTF-8 编码无效。"))
}

pub(super) fn is_safe_https_url(raw: &str) -> bool {
    url::Url::parse(raw).is_ok_and(|u| {
        u.scheme() == "https"
            && u.host().is_some()
            && u.username().is_empty()
            && u.password().is_none()
    })
}

pub(super) fn non_empty(val: &Value) -> Option<String> {
    val.as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}
