//! CurseForge v1 开放 API 原始 JSON 线协议反序列化模型与安全校验工具。

use reqwest::Url;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::error::{DmcError, DmcResult};

/// CurseForge 单个项目的详情视图。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CurseForgeProject {
    /// CurseForge 数字项目 ID。
    pub id: u64,
    /// 项目 slug。
    pub slug: String,
    /// 原始名称。
    pub title: String,
    /// 统一项目类型（mod / modpack / resourcepack / shader / datapack）。
    pub project_type: String,
    /// 简介摘要。
    pub description: String,
    /// 项目官网页面地址。
    pub website_url: Option<String>,
    /// 项目图标地址。
    pub icon_url: Option<String>,
    /// 是否允许第三方启动器直接下载。
    pub allow_distribution: bool,
}

/// 批量反查返回的 CurseForge 文件元数据（供整合包解析使用）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CurseForgeResolvedFile {
    /// 所属 CurseForge 项目 ID。
    pub mod_id: u64,
    /// CurseForge 文件 ID。
    pub file_id: u64,
    /// 文件名。
    pub file_name: String,
    /// 公开下载地址（作者禁用第三方分发时为空）。
    pub download_url: Option<String>,
    /// 文件大小（字节）。
    pub file_length: u64,
    /// 可选 SHA-1 指纹（十六进制小写）。
    pub sha1: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CfEnvelope<T> {
    pub(super) data: T,
    #[serde(default)]
    pub(super) pagination: Option<CfPagination>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CfPagination {
    #[serde(default)]
    pub(super) index: usize,
    #[serde(default)]
    pub(super) page_size: usize,
    #[serde(default)]
    pub(super) total_count: usize,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CfMod {
    pub(super) id: u64,
    #[serde(default)]
    pub(super) slug: String,
    #[serde(default)]
    pub(super) name: String,
    #[serde(default)]
    pub(super) summary: String,
    #[serde(default)]
    pub(super) class_id: Option<u32>,
    #[serde(default)]
    pub(super) download_count: u64,
    #[serde(default)]
    pub(super) thumbs_up_count: u64,
    #[serde(default)]
    pub(super) date_modified: Option<String>,
    #[serde(default)]
    pub(super) allow_mod_distribution: Option<bool>,
    #[serde(default)]
    pub(super) links: Option<CfLinks>,
    #[serde(default)]
    pub(super) logo: Option<CfLogo>,
    #[serde(default)]
    pub(super) categories: Vec<CfCategory>,
    #[serde(default)]
    pub(super) latest_files_indexes: Vec<CfFileIndex>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CfLinks {
    #[serde(default)]
    pub(super) website_url: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CfLogo {
    #[serde(default)]
    pub(super) thumbnail_url: Option<String>,
    #[serde(default)]
    pub(super) url: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CfCategory {
    #[serde(default)]
    pub(super) slug: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CfFileIndex {
    #[serde(default)]
    pub(super) game_version: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CfFile {
    pub(super) id: u64,
    pub(super) mod_id: u64,
    #[serde(default)]
    pub(super) display_name: String,
    #[serde(default)]
    pub(super) file_name: String,
    #[serde(default)]
    pub(super) file_date: String,
    #[serde(default)]
    pub(super) file_length: u64,
    #[serde(default)]
    pub(super) download_url: Option<String>,
    #[serde(default)]
    pub(super) hashes: Vec<CfFileHash>,
    #[serde(default)]
    pub(super) game_versions: Vec<String>,
    #[serde(default)]
    pub(super) is_available: Option<bool>,
}

#[derive(Clone, Debug, Deserialize)]
pub(super) struct CfFileHash {
    pub(super) value: String,
    pub(super) algo: u32,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CfFingerprintResponse {
    #[serde(default)]
    pub(super) exact_matches: Vec<CfFingerprintMatch>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CfFingerprintMatch {
    pub(super) id: u64,
    pub(super) file: CfMatchedFile,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CfMatchedFile {
    pub(super) file_fingerprint: u32,
}

/// 解析 CurseForge 项目标识（支持 `"cf:394468"` 与纯数字 `"394468"`）。
pub fn parse_curseforge_id(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    let digits = trimmed
        .strip_prefix("cf:")
        .or_else(|| trimmed.strip_prefix("CF:"))
        .unwrap_or(trimmed);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse::<u64>().ok().filter(|id| *id > 0)
}

/// 判断原始标识符是否显式带有 `cf:` 前缀。
pub fn is_prefixed_curseforge_id(raw: &str) -> bool {
    let trimmed = raw.trim();
    (trimmed.starts_with("cf:") || trimmed.starts_with("CF:"))
        && parse_curseforge_id(trimmed).is_some()
}

/// 核验 CurseForge CDN 下载地址（仅放行不含凭据的 HTTPS 官方 CDN 域名，或本机回环测试地址）。
pub fn is_valid_curseforge_download_url(raw: &str) -> bool {
    Url::parse(raw).is_ok_and(|url| {
        let Some(host) = url.host_str() else {
            return false;
        };
        let is_loopback = matches!(host, "127.0.0.1" | "::1" | "[::1]" | "localhost");
        let is_cf_cdn = host.eq_ignore_ascii_case("edge.forgecdn.net")
            || host.eq_ignore_ascii_case("mediafilez.forgecdn.net")
            || host.to_ascii_lowercase().ends_with(".forgecdn.net")
            || host.eq_ignore_ascii_case("mod.mcimirror.top")
            || host.to_ascii_lowercase().ends_with(".mcimirror.top");
        url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && ((url.scheme() == "https" && is_cf_cdn && url.port().is_none())
                || (matches!(url.scheme(), "http" | "https") && is_loopback))
    })
}

/// 构造 CurseForge 作者关闭第三方分发（`downloadUrl == null`）时的明确错误与网页下载提示。
pub fn third_party_distribution_disabled_error(
    file_name: &str,
    website_url: Option<&str>,
) -> DmcError {
    let hint = match website_url.filter(|u| u.starts_with("https://")) {
        Some(url) => format!("请在浏览器打开 {url} 手动下载后放入对应目录。"),
        None => "请在 CurseForge 官网手动下载该文件后放入对应目录。".to_owned(),
    };
    DmcError::invalid_params(format!(
        "作者已关闭 CurseForge 第三方启动器直链分发，无法自动下载 {file_name}。"
    ))
    .with_hint(hint)
}

impl super::CurseForgeClient {
    /// 按项目与文件 ID 精准获取单个 CurseForge 发布文件并转为统一版本模型（强校验 `file.mod_id == mod_id`）。
    ///
    /// 优先调用 `POST /v1/mods/files`（兼容官方与 MCIM 镜像），遇网络/404 异常时回退 `GET /v1/mods/{modId}/files/{fileId}`。
    pub async fn get_mod_file(
        &self,
        mod_id: u64,
        file_id: u64,
        project_website_url: Option<&str>,
        cancel: CancellationToken,
    ) -> DmcResult<Option<super::super::modrinth::ModrinthVersion>> {
        super::check_cancel(&cancel)?;
        let post_req = self
            .http
            .post(self.endpoint(&["mods", "files"])?)
            .json(&serde_json::json!({ "fileIds": [file_id] }));
        match self
            .send::<CfEnvelope<Vec<CfFile>>>(post_req, cancel.clone())
            .await
        {
            Ok(env) => {
                let matched = env.data.into_iter().find(|f| {
                    f.id == file_id && f.mod_id == mod_id && f.is_available.unwrap_or(true)
                });
                return Ok(matched.map(|f| super::map::map_file_to_version(f, project_website_url)));
            }
            Err(err)
                if matches!(
                    err.code,
                    crate::error::ErrorCode::NotFound | crate::error::ErrorCode::NetworkError
                ) => {}
            Err(err) => return Err(err),
        }
        let mid = mod_id.to_string();
        let fid = file_id.to_string();
        let get_req = self
            .http
            .get(self.endpoint(&["mods", &mid, "files", &fid])?);
        match self.send::<CfEnvelope<CfFile>>(get_req, cancel).await {
            Ok(env) => {
                let file = env.data;
                if file.id == file_id && file.mod_id == mod_id && file.is_available.unwrap_or(true)
                {
                    Ok(Some(super::map::map_file_to_version(
                        file,
                        project_website_url,
                    )))
                } else {
                    Ok(None)
                }
            }
            Err(err) if err.code == crate::error::ErrorCode::NotFound => Ok(None),
            Err(err) => Err(err),
        }
    }

    /// 通过 CurseForge v1 `slug` 精确查询将文本 slug（自动兼容 `_`→`-`）解析为数字项目 ID。
    pub async fn resolve_mod_id_by_slug(
        &self,
        raw_slug: &str,
        cancel: CancellationToken,
    ) -> DmcResult<Option<u64>> {
        super::check_cancel(&cancel)?;
        let slug = raw_slug.trim().to_ascii_lowercase();
        if slug.is_empty()
            || slug.len() > 128
            || !slug
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return Ok(None);
        }
        let mut candidates = vec![slug.clone()];
        if slug.contains('_') {
            candidates.push(slug.replace('_', "-"));
        }
        for candidate in candidates {
            let params = [
                ("gameId", super::CURSEFORGE_MINECRAFT_GAME_ID.to_string()),
                ("slug", candidate.clone()),
                ("pageSize", "10".to_owned()),
            ];
            let req = self
                .http
                .get(self.endpoint(&["mods", "search"])?)
                .query(&params);
            let env: CfEnvelope<Vec<CfMod>> = self.send(req, cancel.clone()).await?;
            if let Some(hit) = env
                .data
                .iter()
                .find(|m| m.slug.eq_ignore_ascii_case(&candidate))
            {
                return Ok(Some(hit.id));
            }
            if env.data.len() == 1 {
                return Ok(Some(env.data[0].id));
            }
        }
        Ok(None)
    }
}
