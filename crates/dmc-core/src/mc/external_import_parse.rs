//! 解析外部 `.minecraft` 版本清单 JSON（`patches`、`inheritsFrom`、`libraries`、`arguments.game` 与 `id`）。

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::ExternalMcVersionEntry;
use crate::storage::locks::validate_version_segment;
use crate::storage::metadata_dir::open_regular_nofollow;
use crate::storage::paths::is_symlink_or_reparse;
use crate::types::LoaderKind;

const MAX_VERSION_JSON_BYTES: u64 = 8 * 1024 * 1024;

/// 仅解析单个外部版本目录的 JSON 合法性与隔离状态，不扫描统计 `mods`/`saves`。
pub(super) fn has_valid_version_manifest(ver_dir: &Path, version_id: &str) -> bool {
    let json_path = ver_dir.join(format!("{version_id}.json"));
    let Ok((file, len)) = open_regular_nofollow(&json_path) else {
        return false;
    };
    if len > MAX_VERSION_JSON_BYTES {
        return false;
    }
    let mut raw = Vec::new();
    if file
        .take(MAX_VERSION_JSON_BYTES + 1)
        .read_to_end(&mut raw)
        .is_err()
        || raw.len() as u64 > MAX_VERSION_JSON_BYTES
    {
        return false;
    }
    serde_json::from_slice::<Value>(&raw)
        .ok()
        .and_then(|doc| detect_version_and_loader(&doc, version_id))
        .is_some()
}

/// 为内容迁移快速定位目标版本的源内容根目录（避免全盘扫描其余版本与重复计数）。
pub(super) fn resolve_version_content_root(
    canonical_root: &Path,
    version_id: &str,
) -> Option<PathBuf> {
    if version_id.is_empty()
        || matches!(version_id, "." | "..")
        || version_id.contains(['/', '\\', '\0'])
    {
        return None;
    }
    let versions_dir = canonical_root.join("versions");
    if is_real_dir(&versions_dir) {
        let ver_dir = versions_dir.join(version_id);
        if is_real_dir(&ver_dir) && has_valid_version_manifest(&ver_dir, version_id) {
            let isolated =
                is_real_dir(&ver_dir.join("mods")) || is_real_dir(&ver_dir.join("saves"));
            return Some(if isolated {
                ver_dir
            } else {
                canonical_root.to_path_buf()
            });
        }
        // 与 scan_external_minecraft_dir 保持一致：仅当 versions/ 下不存在任何有效版本时才回退单目录模式。
        if let Ok(rd) = fs::read_dir(&versions_dir) {
            for item in rd.flatten() {
                let path = item.path();
                if !is_real_dir(&path) {
                    continue;
                }
                if let Some(id) = item.file_name().to_str() {
                    if has_valid_version_manifest(&path, id) {
                        return None;
                    }
                }
            }
        }
    }
    if canonical_root.file_name().and_then(|n| n.to_str()) == Some(version_id)
        && has_valid_version_manifest(canonical_root, version_id)
    {
        return Some(canonical_root.to_path_buf());
    }
    None
}

/// 读取单个外部版本目录的 `<version_id>.json` 并统计隔离状态及内容目录概览。
pub(super) fn inspect_version_dir(
    mc_root: &Path,
    ver_dir: &Path,
    version_id: &str,
    single_dir_mode: bool,
) -> Option<ExternalMcVersionEntry> {
    let json_path = ver_dir.join(format!("{version_id}.json"));
    let (file, len) = open_regular_nofollow(&json_path).ok()?;
    if len > MAX_VERSION_JSON_BYTES {
        return None;
    }
    let mut raw = Vec::new();
    file.take(MAX_VERSION_JSON_BYTES + 1)
        .read_to_end(&mut raw)
        .ok()?;
    if raw.len() as u64 > MAX_VERSION_JSON_BYTES {
        return None;
    }
    let doc: Value = serde_json::from_slice(&raw).ok()?;
    let (mc_version, loader, loader_version) = detect_version_and_loader(&doc, version_id)?;
    let isolated = is_real_dir(&ver_dir.join("mods")) || is_real_dir(&ver_dir.join("saves"));
    let content_root = if isolated || single_dir_mode {
        ver_dir
    } else {
        mc_root
    };
    Some(ExternalMcVersionEntry {
        version_id: version_id.to_owned(),
        version_dir: ver_dir.to_path_buf(),
        mc_version,
        loader,
        loader_version,
        isolated,
        mods_count: count_mods(&content_root.join("mods")),
        saves_count: count_saves(&content_root.join("saves")),
        has_config: is_real_dir(&content_root.join("config"))
            || is_real_dir(&content_root.join("defaultconfigs")),
        has_resourcepacks: is_real_dir(&content_root.join("resourcepacks")),
        has_shaderpacks: is_real_dir(&content_root.join("shaderpacks")),
    })
}

fn detect_version_and_loader(
    doc: &Value,
    fallback_id: &str,
) -> Option<(String, LoaderKind, String)> {
    let mut mc_version: Option<String> = None;
    let mut loader = LoaderKind::Vanilla;
    let mut loader_version = String::new();

    if let Some(patches) = doc["patches"].as_array() {
        for patch in patches {
            let id = non_empty(&patch["id"]).unwrap_or_default();
            let ver = non_empty(&patch["version"]).unwrap_or_default();
            if ver.is_empty() {
                continue;
            }
            match id.to_ascii_lowercase().as_str() {
                "game" | "minecraft" => mc_version = Some(ver),
                "fabric" | "fabric-loader" => (loader, loader_version) = (LoaderKind::Fabric, ver),
                "neoforge" => (loader, loader_version) = (LoaderKind::NeoForge, ver),
                "forge" => (loader, loader_version) = (LoaderKind::Forge, ver),
                "quilt" | "quilt-loader" => (loader, loader_version) = (LoaderKind::Quilt, ver),
                _ => {}
            }
        }
    }

    if mc_version.is_none() {
        mc_version = non_empty(&doc["inheritsFrom"]).or_else(|| non_empty(&doc["clientVersion"]));
    }
    if let Some(game_args) = doc["arguments"]["game"].as_array() {
        let mut iter = game_args.iter().filter_map(Value::as_str);
        while let Some(arg) = iter.next() {
            match arg {
                "--fml.neoForgeVersion" if loader == LoaderKind::Vanilla => {
                    if let Some(ver) = iter.next().map(str::trim).filter(|s| !s.is_empty()) {
                        (loader, loader_version) = (LoaderKind::NeoForge, ver.to_owned());
                    }
                }
                "--fml.forgeVersion" if loader == LoaderKind::Vanilla => {
                    if let Some(ver) = iter.next().map(str::trim).filter(|s| !s.is_empty()) {
                        (loader, loader_version) = (LoaderKind::Forge, ver.to_owned());
                    }
                }
                "--fml.mcVersion" if mc_version.is_none() => {
                    if let Some(ver) = iter.next().map(str::trim).filter(|s| !s.is_empty()) {
                        mc_version = Some(ver.to_owned());
                    }
                }
                _ => {}
            }
        }
    }

    if loader == LoaderKind::Vanilla {
        if let Some(libs) = doc["libraries"].as_array() {
            for lib in libs {
                if let Some((kind, ver)) =
                    non_empty(&lib["name"]).and_then(|c| parse_loader_from_maven(&c))
                {
                    (loader, loader_version) = (kind, ver);
                    break;
                }
            }
        }
    }

    let json_id = non_empty(&doc["id"]).unwrap_or_else(|| fallback_id.to_owned());
    let (id_mc, id_loader) = parse_version_id_heuristic(&json_id);
    if loader == LoaderKind::Vanilla {
        if let Some((kind, ver)) = id_loader {
            (loader, loader_version) = (kind, ver);
        }
    }
    let final_mc = mc_version.or(id_mc).unwrap_or(json_id);
    validate_version_segment(&final_mc).ok()?;
    if loader != LoaderKind::Vanilla && validate_version_segment(&loader_version).is_err() {
        (loader, loader_version) = (LoaderKind::Vanilla, String::new());
    }
    Some((final_mc, loader, loader_version))
}

fn parse_loader_from_maven(coord: &str) -> Option<(LoaderKind, String)> {
    let mut parts = coord.split(':');
    let (group, artifact, ver) = (parts.next()?, parts.next()?, parts.next()?.trim());
    if ver.is_empty() {
        return None;
    }
    match (group, artifact) {
        ("net.fabricmc", "fabric-loader") => Some((LoaderKind::Fabric, ver.to_owned())),
        ("org.quiltmc", "quilt-loader") => Some((LoaderKind::Quilt, ver.to_owned())),
        ("net.neoforged", "neoforge") => Some((LoaderKind::NeoForge, ver.to_owned())),
        ("net.minecraftforge", "forge") => {
            let cleaned = ver.split_once('-').map(|(_, rhs)| rhs).unwrap_or(ver);
            Some((LoaderKind::Forge, cleaned.to_owned()))
        }
        _ => None,
    }
}

fn parse_version_id_heuristic(id: &str) -> (Option<String>, Option<(LoaderKind, String)>) {
    if let Some((lv, mc)) = id
        .strip_prefix("fabric-loader-")
        .and_then(|r| r.rsplit_once('-'))
    {
        return (
            Some(mc.to_owned()),
            Some((LoaderKind::Fabric, lv.to_owned())),
        );
    }
    if let Some((lv, mc)) = id
        .strip_prefix("quilt-loader-")
        .and_then(|r| r.rsplit_once('-'))
    {
        return (
            Some(mc.to_owned()),
            Some((LoaderKind::Quilt, lv.to_owned())),
        );
    }
    if let Some(lv) = id.strip_prefix("neoforge-") {
        return (None, Some((LoaderKind::NeoForge, lv.to_owned())));
    }
    if let Some((mc, lv)) = id.split_once("-forge-") {
        return (
            Some(mc.to_owned()),
            Some((LoaderKind::Forge, lv.to_owned())),
        );
    }
    (None, None)
}

fn count_mods(mods_dir: &Path) -> usize {
    if !is_real_dir(mods_dir) {
        return 0;
    }
    fs::read_dir(mods_dir)
        .ok()
        .map(|rd| {
            rd.flatten()
                .filter(|e| {
                    fs::symlink_metadata(e.path())
                        .is_ok_and(|m| !is_symlink_or_reparse(&m) && m.is_file())
                        && {
                            let name = e.file_name().to_string_lossy().to_ascii_lowercase();
                            name.ends_with(".jar") || name.ends_with(".jar.disabled")
                        }
                })
                .count()
        })
        .unwrap_or(0)
}

fn count_saves(saves_dir: &Path) -> usize {
    if !is_real_dir(saves_dir) {
        return 0;
    }
    fs::read_dir(saves_dir)
        .ok()
        .map(|rd| {
            rd.flatten()
                .filter(|e| {
                    !e.file_name().to_string_lossy().starts_with('.')
                        && fs::symlink_metadata(e.path())
                            .is_ok_and(|m| !is_symlink_or_reparse(&m) && m.is_dir())
                })
                .count()
        })
        .unwrap_or(0)
}

pub(super) fn is_real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| !is_symlink_or_reparse(&meta) && meta.is_dir())
}

fn non_empty(val: &Value) -> Option<String> {
    val.as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}
