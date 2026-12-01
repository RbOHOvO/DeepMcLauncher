//! BBSMC 中文整合包与资源市场适配器（兼容 Modrinth v2 线协议），
//! 支持项目标记、直链 CDN / CurseForge 跳转 / 网盘外部链接三级识别及容错搜索。

use std::collections::BTreeSet;

use reqwest::Url;
use tokio_util::sync::CancellationToken;

use crate::error::{DmcResult, ErrorCode};

use super::modrinth::{ModrinthClient, ModrinthFile, ModrinthVersion};
use super::{ContentSearchHit, ContentSearchRequest};

/// BBSMC 中文市场 Modrinth v2 兼容接口根地址（无需 API Key）。
pub const BBSMC_API_BASE_URL: &str = "https://api.bbsmc.net/v2";

/// BBSMC 单个发布文件的下载渠道分类。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BbsmcDownloadKind<'a> {
    /// 可直接由启动器拉取的受检 CDN 归档（如 `cdn.bbsmc.net` `.mrpack` / `.zip` / `.jar`）。
    DirectArchive {
        /// 对应的发布文件记录。
        file: &'a ModrinthFile,
        /// 归一化后的安全文件名。
        file_name: String,
    },
    /// 指向 CurseForge 官网下载页的链接，可借 CurseForge / MCIM 批量文件接口自动解析一键安装。
    CurseForgeRedirect {
        /// CurseForge 项目 slug。
        slug: String,
        /// CurseForge 文件数字 ID。
        file_id: u64,
        /// 原始 CurseForge 网页地址（解析受限时作兜底指引）。
        web_url: String,
    },
    /// 作者托管在夸克/百度/123网盘或独立网页的外部链接，需打开浏览器由玩家下载后自动扫描导入。
    ExternalPage {
        /// 规范化的 HTTPS 外部下载页地址。
        url: String,
    },
}

/// 解析 BBSMC 项目标识（剥离可选 `bbsmc:` / `BBSMC:` 前缀并拒绝路径穿越与控制字符）。
pub fn parse_bbsmc_id(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    let inner = trimmed
        .strip_prefix("bbsmc:")
        .or_else(|| trimmed.strip_prefix("BBSMC:"))
        .unwrap_or(trimmed)
        .trim();
    if inner.is_empty()
        || inner.contains(['/', '\\', '?', '#'])
        || inner.contains("..")
        || inner.chars().any(char::is_control)
    {
        return None;
    }
    Some(inner)
}

/// 判断原始项目标识是否显式带有 `bbsmc:` 前缀。
pub fn is_prefixed_bbsmc_id(raw: &str) -> bool {
    let trimmed = raw.trim();
    (trimmed.starts_with("bbsmc:") || trimmed.starts_with("BBSMC:"))
        && parse_bbsmc_id(trimmed).is_some()
}

/// 构造 BBSMC 官网项目详情页链接。
pub fn bbsmc_project_page_url(project_type: &str, slug_or_id: &str) -> String {
    let clean = parse_bbsmc_id(slug_or_id).unwrap_or(slug_or_id);
    let section = match project_type.trim().to_ascii_lowercase().as_str() {
        "modpack" => "modpack",
        "shader" => "shader",
        "resourcepack" => "texturepack",
        "datapack" => "datapack",
        _ => "mod",
    };
    format!("https://bbsmc.net/{section}/{clean}")
}

/// 判断 URL 是否属于可直接由启动器下载的受检 BBSMC / Modrinth / CurseForge CDN 域名（或回环测试地址）。
pub fn is_valid_bbsmc_direct_url(raw: &str) -> bool {
    Url::parse(raw).is_ok_and(|url| {
        let Some(host) = url.host_str() else {
            return false;
        };
        let low = host.to_ascii_lowercase();
        let is_loopback = matches!(low.as_str(), "127.0.0.1" | "::1" | "[::1]" | "localhost");
        let is_cdn = low == "cdn.bbsmc.net"
            || low.ends_with(".bbsmc.net")
            || low == "cdn.modrinth.com"
            || low == "edge.forgecdn.net"
            || low == "mediafilez.forgecdn.net"
            || low.ends_with(".forgecdn.net")
            || low == "mod.mcimirror.top"
            || low.ends_with(".mcimirror.top");
        url.username().is_empty()
            && url.password().is_none()
            && ((url.scheme() == "https" && is_cdn && url.port().is_none())
                || (matches!(url.scheme(), "http" | "https") && is_loopback))
    })
}

/// 解析 BBSMC 转发的 CurseForge 官网下载链接（如 `https://www.curseforge.com/minecraft/modpacks/<slug>/download/<file_id>`）。
pub fn parse_curseforge_web_download_url(raw: &str) -> Option<(String, u64)> {
    let url = Url::parse(raw).ok()?;
    let host = url.host_str()?.to_ascii_lowercase();
    if url.scheme() != "https" || (host != "www.curseforge.com" && host != "curseforge.com") {
        return None;
    }
    let segs: Vec<&str> = url.path_segments()?.filter(|s| !s.is_empty()).collect();
    // 形式：/minecraft/<section>/<slug>/(download|files)/<file_id>
    if segs.len() >= 5
        && segs[0].eq_ignore_ascii_case("minecraft")
        && matches!(segs[3].to_ascii_lowercase().as_str(), "download" | "files")
    {
        let slug = segs[2].trim();
        let file_id = segs[4].trim().parse::<u64>().ok().filter(|id| *id > 0)?;
        if !slug.is_empty() {
            return Some((slug.to_owned(), file_id));
        }
    }
    None
}

/// 从文件记录与下载 URL 推导干净归档文件名。
fn infer_archive_filename(file: &ModrinthFile) -> Option<String> {
    let candidate = file.filename.trim();
    let name = if !candidate.is_empty() {
        candidate.to_owned()
    } else {
        let url = Url::parse(&file.url).ok()?;
        let last = url.path_segments()?.next_back()?.trim();
        percent_decode_utf8(last)
    };
    let clean = name.trim();
    if clean.is_empty()
        || clean.contains(['/', '\\', ':', '<', '>', '"', '|', '?', '*'])
        || clean.chars().any(char::is_control)
    {
        return None;
    }
    Some(clean.to_owned())
}

fn percent_decode_utf8(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| input.to_owned())
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// 识别 BBSMC 发布版本的主下载方式：直链 CDN 归档、CurseForge 跳转链接或外部网盘页。
pub fn classify_bbsmc_version<'a>(
    version: &'a ModrinthVersion,
    valid_name: impl Fn(&str) -> bool,
) -> Option<BbsmcDownloadKind<'a>> {
    let ordered = version
        .files
        .iter()
        .filter(|f| f.primary)
        .chain(version.files.iter().filter(|f| !f.primary));

    for file in ordered {
        let url = file.url.trim();
        if url.is_empty() {
            continue;
        }
        if is_valid_bbsmc_direct_url(url) {
            if let Some(name) = infer_archive_filename(file) {
                if valid_name(&name) {
                    return Some(BbsmcDownloadKind::DirectArchive {
                        file,
                        file_name: name,
                    });
                }
            }
        }
        if let Some((slug, file_id)) = parse_curseforge_web_download_url(url) {
            return Some(BbsmcDownloadKind::CurseForgeRedirect {
                slug,
                file_id,
                web_url: url.to_owned(),
            });
        }
        if Url::parse(url).is_ok_and(|u| u.scheme() == "https" && u.host_str().is_some()) {
            return Some(BbsmcDownloadKind::ExternalPage {
                url: url.to_owned(),
            });
        }
    }
    None
}

/// 将 BBSMC 返回的搜索条目打上 `"bbsmc"` 来源、`bbsmc:` 项目前缀与项目主页链接。
pub fn tag_bbsmc_hit(hit: &mut ContentSearchHit) {
    let raw_id = parse_bbsmc_id(&hit.project_id)
        .unwrap_or(&hit.project_id)
        .to_owned();
    hit.source = "bbsmc".to_owned();
    hit.project_id = format!("bbsmc:{raw_id}");
    if hit.website_url.is_none() {
        let key = if hit.slug.trim().is_empty() {
            raw_id.as_str()
        } else {
            hit.slug.trim()
        };
        hit.website_url = Some(bbsmc_project_page_url(&hit.project_type, key));
    }
}

/// 将 BBSMC 发布版本标记为 `"bbsmc"` 来源，并对纯网盘/外部页版本标注 `third_party_download_allowed = false`。
pub fn tag_bbsmc_version(version: &mut ModrinthVersion, slug_or_id: &str, project_type: &str) {
    version.source = "bbsmc".to_owned();
    let kind = classify_bbsmc_version(version, |name| {
        let low = name.to_ascii_lowercase();
        low.ends_with(".mrpack") || low.ends_with(".zip") || low.ends_with(".jar")
    });
    match kind {
        Some(BbsmcDownloadKind::DirectArchive { .. }) => {
            version.third_party_download_allowed = true;
            if version.website_url.is_none() {
                version.website_url = Some(bbsmc_project_page_url(project_type, slug_or_id));
            }
        }
        Some(BbsmcDownloadKind::CurseForgeRedirect { web_url, .. }) => {
            version.third_party_download_allowed = true;
            version.website_url = Some(web_url);
        }
        Some(BbsmcDownloadKind::ExternalPage { url }) => {
            version.third_party_download_allowed = false;
            version.website_url = Some(url);
        }
        None => {
            version.third_party_download_allowed = false;
            if version.website_url.is_none() {
                version.website_url = Some(bbsmc_project_page_url(project_type, slug_or_id));
            }
        }
    }
}

/// 执行 BBSMC 搜索并在纯 BBSMC 来源下保留网络断线态；聚合模式下由调用方容错忽略错误。
pub(super) async fn search_bbsmc_page(
    client: &ModrinthClient,
    req: &ContentSearchRequest,
    cancel: CancellationToken,
) -> DmcResult<(Vec<ContentSearchHit>, usize, bool)> {
    let lookup = ContentSearchRequest {
        limit: req.limit.min(50),
        ..req.clone()
    };
    match client.search_projects_page(&lookup, cancel).await {
        Ok(mut batch) => {
            for hit in &mut batch.hits {
                tag_bbsmc_hit(hit);
            }
            let total = batch.total_hits.max(batch.hits.len());
            Ok((batch.hits, total, false))
        }
        Err(err) if err.code == ErrorCode::NetworkError => Ok((Vec::new(), 0, true)),
        Err(err) => Err(err),
    }
}

/// Rank and deduplicate a community search window before applying its page offset.
pub(super) fn rank_bbsmc(
    mut bbsmc_sorted: Vec<ContentSearchHit>,
    query: &str,
) -> Vec<ContentSearchHit> {
    let q_low = query.trim().to_ascii_lowercase();
    if !q_low.is_empty() {
        bbsmc_sorted.sort_by(|a, b| {
            let a_match = a.title.to_ascii_lowercase().contains(&q_low);
            let b_match = b.title.to_ascii_lowercase().contains(&q_low);
            b_match
                .cmp(&a_match)
                .then_with(|| b.downloads.cmp(&a.downloads))
        });
    }
    let mut seen_ids = BTreeSet::new();
    bbsmc_sorted.retain(|hit| seen_ids.insert(hit.project_id.clone()));
    bbsmc_sorted
}
