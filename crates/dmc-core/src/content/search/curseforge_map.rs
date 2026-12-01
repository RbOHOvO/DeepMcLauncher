//! CurseForge v1 分类、加载器、排序与响应模型的无状态转换器。

use std::collections::{BTreeMap, BTreeSet};

use crate::error::{DmcError, DmcResult};
use crate::net::client::redact_url_userinfo;
use crate::types::LoaderKind;

use super::super::modrinth::{ModrinthFile, ModrinthVersion};
use super::super::{ContentSearchHit, ContentSearchRequest};
use super::types::{CfEnvelope, CfFile, CfMod};

/// CurseForge Minecraft 游戏编号。
pub const CURSEFORGE_MINECRAFT_GAME_ID: u32 = 432;
/// CurseForge 模组分区编号。
pub const CF_CLASS_MOD: u32 = 6;
/// CurseForge 整合包分区编号。
pub const CF_CLASS_MODPACK: u32 = 4471;
/// CurseForge 资源包分区编号。
pub const CF_CLASS_RESOURCEPACK: u32 = 12;
/// CurseForge 光影包分区编号。
pub const CF_CLASS_SHADER: u32 = 6552;
/// CurseForge 数据包分区编号。
pub const CF_CLASS_DATAPACK: u32 = 6945;

/// 将统一项目类型映射为 CurseForge `classId`。
pub fn class_id_for_type(project_type: Option<&str>) -> u32 {
    match project_type.map(str::trim) {
        Some("modpack") => CF_CLASS_MODPACK,
        Some("resourcepack") => CF_CLASS_RESOURCEPACK,
        Some("shader") => CF_CLASS_SHADER,
        Some("datapack") => CF_CLASS_DATAPACK,
        _ => CF_CLASS_MOD,
    }
}

/// 将 CurseForge `classId` 反向映射为统一项目类型。
pub fn project_type_for_class_id(class_id: Option<u32>) -> &'static str {
    match class_id {
        Some(CF_CLASS_MODPACK) => "modpack",
        Some(CF_CLASS_RESOURCEPACK) => "resourcepack",
        Some(CF_CLASS_SHADER) => "shader",
        Some(CF_CLASS_DATAPACK) => "datapack",
        _ => "mod",
    }
}

/// 将内部加载器枚举映射为 CurseForge `modLoaderType` 数值。
pub fn mod_loader_type(loader: LoaderKind) -> Option<u32> {
    match loader {
        LoaderKind::Forge => Some(1),
        LoaderKind::Fabric => Some(4),
        LoaderKind::Quilt => Some(5),
        LoaderKind::NeoForge => Some(6),
        LoaderKind::Vanilla => None,
    }
}

/// 将统一排序键映射为 CurseForge `sortField`（2=Popularity, 3=LastUpdated, 6=TotalDownloads, 11=ReleasedDate）。
pub fn resolve_curseforge_sort(req: &ContentSearchRequest) -> u32 {
    match req.sort.as_deref().map(str::trim) {
        Some("downloads") => 6,
        Some("updated") => 3,
        Some("newest") => 11,
        Some("follows") => 2,
        _ => 2,
    }
}

/// 将市场统一分类 slug 映射为对应分区的 CurseForge `categoryId`。
pub fn category_id_for(class_id: u32, category: Option<&str>) -> Option<u32> {
    let cat = category.map(str::trim).filter(|s| !s.is_empty())?;
    match (class_id, cat) {
        (CF_CLASS_MOD, "optimization") => Some(6814),
        (CF_CLASS_MOD, "technology") => Some(412),
        (CF_CLASS_MOD, "magic") => Some(419),
        (CF_CLASS_MOD, "adventure") => Some(422),
        (CF_CLASS_MOD, "utility" | "management") => Some(5191),
        (CF_CLASS_MOD, "worldgen") => Some(406),
        (CF_CLASS_MOD, "decoration") => Some(424),
        (CF_CLASS_MOD, "equipment") => Some(434),
        (CF_CLASS_MOD, "food") => Some(436),
        (CF_CLASS_MOD, "mobs") => Some(411),
        (CF_CLASS_MOD, "storage") => Some(420),
        (CF_CLASS_MOD, "social") => Some(435),
        (CF_CLASS_MOD, "library") => Some(421),
        (CF_CLASS_MODPACK, "optimization") => Some(4481),
        (CF_CLASS_MODPACK, "technology") => Some(4472),
        (CF_CLASS_MODPACK, "magic") => Some(4473),
        (CF_CLASS_MODPACK, "adventure") => Some(4475),
        (CF_CLASS_MODPACK, "challenging") => Some(4479),
        (CF_CLASS_MODPACK, "combat") => Some(4483),
        (CF_CLASS_MODPACK, "kitchen-sink") => Some(4482),
        (CF_CLASS_MODPACK, "quests") => Some(4478),
        (CF_CLASS_MODPACK, "multiplayer") => Some(4484),
        (CF_CLASS_SHADER, "realistic" | "semi-realistic") => Some(6553),
        (CF_CLASS_SHADER, "fantasy") => Some(6554),
        (CF_CLASS_SHADER, "vanilla-like") => Some(6555),
        (CF_CLASS_RESOURCEPACK, "realistic") => Some(400),
        (CF_CLASS_RESOURCEPACK, "simplistic" | "tweaks") => Some(403),
        (CF_CLASS_RESOURCEPACK, "models") => Some(404),
        (CF_CLASS_RESOURCEPACK, "themed") => Some(402),
        (CF_CLASS_DATAPACK, "adventure") => Some(6948),
        (CF_CLASS_DATAPACK, "magic") => Some(6952),
        (CF_CLASS_DATAPACK, "utility") => Some(6953),
        _ => None,
    }
}

fn normalize_cf_category_slug(raw: &str) -> Option<&'static str> {
    match raw {
        "performance" | "small-light" => Some("optimization"),
        "technology" | "tech" | "technology-automation" | "technology-energy" => Some("technology"),
        "magic" => Some("magic"),
        "adventure-rpg" | "adventure-and-rpg" | "adventure" | "exploration" => Some("adventure"),
        "utility-qol" | "utility" | "map-information" => Some("utility"),
        "world-gen" | "world-biomes" | "world-structures" | "world-dimensions" => Some("worldgen"),
        "cosmetic" => Some("decoration"),
        "armor-weapons-tools" => Some("equipment"),
        "mc-food" | "technology-farming" => Some("food"),
        "world-mobs" => Some("mobs"),
        "storage" => Some("storage"),
        "server-utility" | "multiplayer" => Some("social"),
        "library-api" | "library" => Some("library"),
        "quests" => Some("quests"),
        "hardcore" => Some("challenging"),
        "combat-pvp" => Some("combat"),
        "extra-large" => Some("kitchen-sink"),
        "realistic" | "photo-realistic" => Some("realistic"),
        "fantasy" => Some("fantasy"),
        "vanilla" => Some("vanilla-like"),
        "animated" => Some("models"),
        "traditional" => Some("simplistic"),
        _ => None,
    }
}

/// 剥离 CurseForge `gameVersions` 中混杂的加载器与运行环境标签，返回 `(game_versions, loaders)`。
pub fn split_game_versions_and_loaders(raw: &[String]) -> (Vec<String>, Vec<String>) {
    let mut game_versions = Vec::new();
    let mut loaders = Vec::new();
    let mut seen_versions = BTreeSet::new();
    let mut seen_loaders = BTreeSet::new();

    for token in raw.iter().map(|s| s.trim()).filter(|s| !s.is_empty()) {
        match token.to_ascii_lowercase().as_str() {
            "fabric" | "neoforge" | "forge" | "quilt" | "iris" | "optifine" => {
                let lower = token.to_ascii_lowercase();
                if seen_loaders.insert(lower.clone()) {
                    loaders.push(lower);
                }
            }
            "client" | "server" => {}
            lower if lower.starts_with("java ") => {}
            _ => {
                if token.chars().next().is_some_and(|c| c.is_ascii_digit())
                    && seen_versions.insert(token.to_owned())
                {
                    game_versions.push(token.to_owned());
                }
            }
        }
    }
    (game_versions, loaders)
}

/// 清理公开展示与下载 URL，移除查询串、片段与潜在用户凭据。
pub(super) fn sanitize_public_url(raw: &str) -> String {
    let end = raw.find(['?', '#']).unwrap_or(raw.len());
    redact_url_userinfo(&raw[..end])
}

/// 将 CurseForge 模组对象转为统一市场搜索命中项。
pub(super) fn map_mod_to_hit(item: CfMod, fallback_type: &str) -> ContentSearchHit {
    let project_type = item
        .class_id
        .map(|id| project_type_for_class_id(Some(id)).to_owned())
        .unwrap_or_else(|| fallback_type.to_owned());
    let mut display_categories = Vec::new();
    for cat in &item.categories {
        if let Some(norm) = normalize_cf_category_slug(&cat.slug) {
            let owned = norm.to_owned();
            if !display_categories.contains(&owned) {
                display_categories.push(owned);
            }
        }
    }
    let mut versions = Vec::new();
    let mut seen_versions = BTreeSet::new();
    for idx in &item.latest_files_indexes {
        let gv = idx.game_version.trim();
        if !gv.is_empty() && seen_versions.insert(gv.to_owned()) {
            versions.push(gv.to_owned());
        }
    }
    let icon_url = item
        .logo
        .and_then(|l| l.thumbnail_url.or(l.url))
        .map(|u| sanitize_public_url(&u))
        .filter(|u| u.starts_with("https://"));
    let website_url = item
        .links
        .and_then(|l| l.website_url)
        .map(|u| sanitize_public_url(&u))
        .filter(|u| u.starts_with("https://"));
    ContentSearchHit {
        project_id: format!("cf:{}", item.id),
        slug: item.slug,
        title: item.name,
        description: item.summary,
        project_type,
        downloads: item.download_count,
        follows: item.thumbs_up_count,
        display_categories,
        versions,
        date_modified: item.date_modified,
        icon_url,
        mcmod_url: None,
        source: "curseforge".to_owned(),
        curseforge_id: Some(item.id),
        website_url,
        allow_distribution: item.allow_mod_distribution.unwrap_or(true),
    }
}

/// 将 CurseForge 文件对象转为统一的发布版本结构（明确标注第三方分发限制状态）。
pub(super) fn map_file_to_version(
    file: CfFile,
    project_website_url: Option<&str>,
) -> ModrinthVersion {
    let (game_versions, loaders) = split_game_versions_and_loaders(&file.game_versions);
    let mut hashes = BTreeMap::new();
    for h in &file.hashes {
        let val = h.value.trim().to_ascii_lowercase();
        if !val.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        match h.algo {
            1 if val.len() == 40 => {
                hashes.insert("sha1".to_owned(), val);
            }
            2 if val.len() == 32 => {
                hashes.insert("md5".to_owned(), val);
            }
            _ => {}
        }
    }
    let clean_url = file
        .download_url
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty())
        .map(sanitize_public_url)
        .unwrap_or_default();
    let third_party_allowed = !clean_url.is_empty();
    let version_number = if file.display_name.trim().is_empty() {
        file.file_name.clone()
    } else {
        file.display_name.clone()
    };
    let website_url = project_website_url
        .map(|base| format!("{}/files/{}", base.trim_end_matches('/'), file.id))
        .or_else(|| {
            Some(format!(
                "https://www.curseforge.com/projects/{}/files/{}",
                file.mod_id, file.id
            ))
        });
    ModrinthVersion {
        id: file.id.to_string(),
        project_id: format!("cf:{}", file.mod_id),
        version_number,
        date_published: file.file_date,
        game_versions,
        loaders,
        files: vec![ModrinthFile {
            filename: file.file_name,
            url: clean_url,
            primary: true,
            size: file.file_length,
            hashes,
        }],
        source: "curseforge".to_owned(),
        third_party_download_allowed: third_party_allowed,
        website_url,
    }
}

/// 离线解析 CurseForge 搜索响应（单元测试用）。
pub fn parse_curseforge_search_response(
    response: &str,
    fallback_type: &str,
) -> DmcResult<Vec<ContentSearchHit>> {
    let env: CfEnvelope<Vec<CfMod>> = serde_json::from_str(response)
        .map_err(|_| DmcError::invalid_params("Invalid CurseForge search JSON response"))?;
    Ok(env
        .data
        .into_iter()
        .map(|item| map_mod_to_hit(item, fallback_type))
        .collect())
}

/// 离线解析 CurseForge 文件列表响应（单元测试用）。
pub fn parse_curseforge_files_response(
    response: &str,
    website_url: Option<&str>,
) -> DmcResult<Vec<ModrinthVersion>> {
    let env: CfEnvelope<Vec<CfFile>> = serde_json::from_str(response)
        .map_err(|_| DmcError::invalid_params("Invalid CurseForge files JSON response"))?;
    Ok(env
        .data
        .into_iter()
        .map(|file| map_file_to_version(file, website_url))
        .collect())
}
