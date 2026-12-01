//! 模组 JAR 图标路径解析、智能目录回退与套娃包装 JAR（Jar-in-Jar）元信息提取。
//!
//! 单图严格限流 1 MiB 并核验 PNG / WebP / JPEG / GIF 魔数，避免资源包或 GUI 图标精灵误匹配。

use std::cmp::Reverse;
use std::io::{Cursor, Read, Seek};

use base64::{engine::general_purpose::STANDARD, Engine as _};
use zip::ZipArchive;

use super::{extract_from_archive, ModDisplayMeta};

const MAX_ICON_BYTES: u64 = 1024 * 1024;
const MAX_SCAN_ENTRIES: usize = 4096;
const MAX_NESTED_JARS: usize = 24;
const MAX_NESTED_JAR_BYTES: u64 = 8 * 1024 * 1024;
const MAX_NESTED_TOTAL_BYTES: u64 = 24 * 1024 * 1024;

const SKIP_NESTED_PREFIXES: &[&str] = &[
    "kotlin-stdlib",
    "kotlinx-",
    "kotlin-reflect",
    "slf4j-",
    "netty-",
    "guava-",
    "gson-",
    "asm-",
    "runtime-",
    "annotations-",
    "jsr305-",
    "checker-qual",
    "error_prone",
    "failureaccess",
    "listenablefuture",
    "j2objc-",
    "bytecodecs-",
    "yabn-",
];

/// 在外层 JAR 缺失元数据时，有限遍历 `META-INF/jarjar/` 与 `META-INF/jars/` 提取套娃包装模组元数据。
pub(super) fn extract_nested_wrapper_meta<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
) -> Option<ModDisplayMeta> {
    let mut candidates: Vec<(bool, u64, String)> = Vec::new();
    let count = archive.len().min(MAX_SCAN_ENTRIES);
    for idx in 0..count {
        let Some(name) = archive.name_for_index(idx) else {
            continue;
        };
        if !(name.starts_with("META-INF/jarjar/") || name.starts_with("META-INF/jars/"))
            || !name
                .rsplit_once('.')
                .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("jar"))
        {
            continue;
        }
        let Ok(entry) = archive.by_index(idx) else {
            continue;
        };
        let size = entry.size();
        if size == 0 || size > MAX_NESTED_JAR_BYTES {
            continue;
        }
        let name = entry.name();
        let file_lower = name.rsplit('/').next().unwrap_or(name).to_ascii_lowercase();
        if SKIP_NESTED_PREFIXES
            .iter()
            .any(|prefix| file_lower.starts_with(prefix))
        {
            continue;
        }
        let likely_mod = file_lower.contains("-mod.")
            || file_lower.contains("kffmod")
            || file_lower.contains("connector");
        candidates.push((likely_mod, size, name.to_owned()));
    }
    candidates.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| a.1.cmp(&b.1))
            .then(a.2.cmp(&b.2))
    });

    let mut total_read = 0u64;
    let mut first_with_id: Option<ModDisplayMeta> = None;
    for (_, _, name) in candidates.into_iter().take(MAX_NESTED_JARS) {
        let Ok(entry) = archive.by_name(&name) else {
            continue;
        };
        let size = entry.size();
        if size == 0
            || size > MAX_NESTED_JAR_BYTES
            || total_read.saturating_add(size) > MAX_NESTED_TOTAL_BYTES
        {
            continue;
        }
        let mut buf = Vec::with_capacity(size as usize);
        if entry
            .take(MAX_NESTED_JAR_BYTES + 1)
            .read_to_end(&mut buf)
            .is_err()
            || buf.len() as u64 > MAX_NESTED_JAR_BYTES
        {
            continue;
        }
        total_read = total_read.saturating_add(buf.len() as u64);
        let Ok(mut nested) = ZipArchive::new(Cursor::new(buf)) else {
            continue;
        };
        let meta = extract_from_archive(&mut nested, false);
        if meta.mod_id.is_some() && meta.icon_data_url.is_some() {
            return Some(meta);
        }
        if meta.mod_id.is_some() && first_with_id.is_none() {
            first_with_id = Some(meta);
        }
    }
    first_with_id
}

/// 解析模组声明的 `icon` / `logoFile`：依次尝试原路径、`META-INF/`、`assets/<mod_id>/` 及大小写忽略匹配。
pub(super) fn resolve_declared_icon<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    raw_path: &str,
    mod_id: Option<&str>,
) -> Option<String> {
    let entry = normalize_zip_entry(raw_path)?;
    let mut tries = vec![entry.clone()];
    if !entry.starts_with("META-INF/") {
        tries.push(format!("META-INF/{entry}"));
    }
    if let Some(id) = mod_id.filter(|s| !s.is_empty()) {
        if !entry.starts_with("assets/") {
            tries.push(format!("assets/{id}/{entry}"));
        }
    }
    for candidate in &tries {
        if let Some(url) = read_icon_data_url(archive, candidate) {
            return Some(url);
        }
    }
    // The central directory already contains the names in by_index order.
    for idx in 0..archive.len().min(MAX_SCAN_ENTRIES) {
        if archive
            .name_for_index(idx)
            .is_some_and(|name| tries.iter().any(|want| name.eq_ignore_ascii_case(want)))
        {
            if let Ok(name) = archive.by_index(idx).map(|entry| entry.name().to_owned()) {
                if let Some(url) = read_icon_data_url(archive, &name) {
                    return Some(url);
                }
            }
        }
    }
    None
}

/// 在未声明或声明失效时，按常见根路径、`assets/<mod_id>/` 及受限目录扫描寻找图标。
pub(super) fn find_fallback_icon<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    mod_id: Option<&str>,
) -> Option<String> {
    let mut exact = vec![
        "icon.png".to_owned(),
        "logo.png".to_owned(),
        "pack.png".to_owned(),
        "mod_logo.png".to_owned(),
        "META-INF/icon.png".to_owned(),
        "META-INF/logo.png".to_owned(),
    ];
    if let Some(raw_id) = mod_id.map(str::trim).filter(|s| !s.is_empty()) {
        let lower = raw_id.to_ascii_lowercase();
        let hyphen = lower.replace('_', "-");
        let variants = if hyphen != lower {
            vec![lower, hyphen]
        } else {
            vec![lower]
        };
        for id in variants {
            exact.extend([
                format!("assets/{id}/icon.png"),
                format!("assets/{id}/logo.png"),
                format!("assets/{id}/{id}.png"),
                format!("assets/{id}/{id}-icon.png"),
                format!("assets/{id}/{id}_icon.png"),
                format!("assets/{id}/{id}-logo.png"),
                format!("assets/{id}/{id}_logo.png"),
                format!("{id}.png"),
                format!("{id}-icon.png"),
                format!("{id}_icon.png"),
                format!("{id}-logo.png"),
                format!("{id}_logo.png"),
            ]);
        }
    }
    for path in &exact {
        if let Some(url) = read_icon_data_url(archive, path) {
            return Some(url);
        }
    }
    scan_fallback_icon(archive, mod_id)
}

fn scan_fallback_icon<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    mod_id: Option<&str>,
) -> Option<String> {
    let mod_id_lower = mod_id.map(str::to_ascii_lowercase);
    let mut scored: Vec<(u8, usize, String)> = Vec::new();
    let count = archive.len().min(MAX_SCAN_ENTRIES);
    for idx in 0..count {
        // Opening a ZIP member seeks to its local header and sets up the decoder.
        // Most members are classes or textures whose names rule them out.
        let Some(score) = archive
            .name_for_index(idx)
            .and_then(|name| score_icon_candidate(name, mod_id_lower.as_deref()))
        else {
            continue;
        };
        let Ok(entry) = archive.by_index(idx) else {
            continue;
        };
        if entry.size() > 0 && entry.size() <= MAX_ICON_BYTES {
            let name = entry.name();
            scored.push((score, name.len(), name.to_owned()));
        }
    }
    scored.sort_by(|a, b| {
        Reverse(a.0)
            .cmp(&Reverse(b.0))
            .then(a.1.cmp(&b.1))
            .then(a.2.cmp(&b.2))
    });
    for (_, _, name) in scored.into_iter().take(6) {
        if let Some(url) = read_icon_data_url(archive, &name) {
            return Some(url);
        }
    }
    None
}

fn score_icon_candidate(name: &str, mod_id_lower: Option<&str>) -> Option<u8> {
    let (_, ext) = name.rsplit_once('.')?;
    if !["png", "webp", "jpg", "jpeg", "gif"]
        .iter()
        .any(|want| ext.eq_ignore_ascii_case(want))
    {
        return None;
    }
    let lower = name.to_ascii_lowercase();
    if lower.starts_with("resourcepacks/")
        || lower.starts_with("datapacks/")
        || lower.contains("/textures/")
        || lower.contains("tlm_custom_pack/")
    {
        return None;
    }
    let file = lower.rsplit('/').next().unwrap_or(&lower);
    let has_icon_word = file.contains("icon") || file.contains("logo");
    let is_banner = file.contains("banner") || file.contains("background") || file.contains("_bg.");
    let slash_count = lower.matches('/').count();
    if slash_count == 0 {
        return Some(if has_icon_word && !is_banner {
            100
        } else if !is_banner {
            65
        } else {
            50
        });
    }
    if slash_count == 1 && lower.starts_with("meta-inf/") && has_icon_word && !is_banner {
        return Some(90);
    }
    if slash_count == 2 && lower.starts_with("assets/") && !is_banner {
        let ns = lower.split('/').nth(1).unwrap_or("");
        let matches_id = mod_id_lower.is_some_and(|id| ns == id);
        if matches_id && (has_icon_word || file.starts_with(ns)) {
            return Some(85);
        }
        if has_icon_word {
            return Some(75);
        }
    }
    None
}

fn normalize_zip_entry(raw: &str) -> Option<String> {
    let normalized = raw.trim().replace('\\', "/");
    let stripped = normalized.trim_start_matches("./").trim_start_matches('/');
    if stripped.is_empty() || stripped.split('/').any(|seg| seg == "..") {
        return None;
    }
    Some(stripped.to_owned())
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
