//! 可取消的 Modrinth v2 市场请求、兼容过滤与响应解析。

use std::collections::BTreeMap;
use std::path::Path;

use reqwest::{Client, RequestBuilder, StatusCode, Url};
use schemars::JsonSchema;
use serde::de::{DeserializeOwned, Deserializer};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio_util::sync::CancellationToken;

use crate::error::{DmcError, DmcResult};
use crate::net::client::{redact_url_userinfo, sanitize_reqwest_error};
use crate::storage::AppDb;
use crate::types::{AssetKind, DownloadItem, HashSpec, LoaderKind};

use super::{
    check_cancel, format_bilingual_title, mcmod_url, ContentSearchHit, ContentSearchRequest,
};

/// Modrinth v2 的正式 API 地址。
pub const MODRINTH_API_BASE_URL: &str = "https://api.modrinth.com/v2";

/// Modrinth 市场客户端，共享应用代理与 HTTP 连接池。
#[derive(Clone)]
pub struct ModrinthClient {
    http: Client,
    base_url: String,
}

/// Modrinth 项目详情中的稳定标识和基本展示信息。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ModrinthProject {
    /// 稳定项目 ID。
    pub id: String,
    /// 项目 slug。
    pub slug: String,
    /// 项目原始标题。
    pub title: String,
    /// 项目类型。
    pub project_type: String,
    /// 项目简介。
    #[serde(default)]
    pub description: String,
}

/// 一个 Modrinth 发布版本与可下载文件。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ModrinthVersion {
    /// 远端版本 ID。
    pub id: String,
    /// 所属项目 ID。
    pub project_id: String,
    /// 作者声明的版本号。
    pub version_number: String,
    /// 发布时刻，采用 ISO 8601。
    pub date_published: String,
    /// 明确声明兼容的 Minecraft 版本。
    pub game_versions: Vec<String>,
    /// 明确声明兼容的加载器。
    pub loaders: Vec<String>,
    /// 当前发布提供的文件。
    pub files: Vec<ModrinthFile>,
}

/// Modrinth 发布版本中的一个文件。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ModrinthFile {
    /// 远端给出的文件名。
    pub filename: String,
    /// 文件下载地址。
    #[serde(deserialize_with = "public_file_url")]
    pub url: String,
    /// 是否为该版本的主文件。
    pub primary: bool,
    /// 该文件大小（字节）。
    pub size: u64,
    /// 以算法为键的十六进制指纹。
    pub hashes: BTreeMap<String, String>,
}

impl ModrinthVersion {
    /// 检查发布版本是否明确支持指定的游戏版本和加载器。
    pub fn supports(&self, loader: LoaderKind, mc_version: &str) -> bool {
        let loader = loader.to_string();
        self.loaders.contains(&loader) && self.game_versions.iter().any(|v| v == mc_version)
    }
}

impl ModrinthClient {
    /// 使用正式 API 档位和应用配置的 HTTP 客户端。
    pub fn new(http: Client) -> Self {
        Self::with_base_url(http, MODRINTH_API_BASE_URL)
    }

    /// 使用自定义 API 根地址和 HTTP 客户端。
    pub fn with_base_url(http: Client, base_url: impl Into<String>) -> Self {
        Self {
            http,
            base_url: base_url.into(),
        }
    }

    /// 根据文本和兼容条件查询市场项目。
    pub async fn search_projects(
        &self,
        req: &ContentSearchRequest,
        cancel: CancellationToken,
    ) -> DmcResult<Vec<ContentSearchHit>> {
        check_cancel(&cancel)?;
        if req.limit == 0 {
            return Ok(Vec::new());
        }
        let params = [
            ("query", req.query.clone()),
            ("facets", build_modrinth_facets(req).to_string()),
            ("limit", req.limit.min(100).to_string()),
        ];
        let request = self.http.get(self.endpoint(&["search"])?).query(&params);
        Ok(self.send::<SearchResponse>(request, cancel).await?.hits)
    }

    /// 按 ID 或 slug 获取项目详情。
    pub async fn get_project(
        &self,
        id_or_slug: &str,
        cancel: CancellationToken,
    ) -> DmcResult<ModrinthProject> {
        self.send(
            self.http.get(self.endpoint(&["project", id_or_slug])?),
            cancel,
        )
        .await
    }

    /// 列出项目发布版本，按所给的加载器和游戏版本筛选。
    pub async fn list_project_versions(
        &self,
        id_or_slug: &str,
        loaders: &[LoaderKind],
        game_versions: &[String],
        cancel: CancellationToken,
    ) -> DmcResult<Vec<ModrinthVersion>> {
        let mut params = Vec::new();
        if !loaders.is_empty() {
            params.push(("loaders", json!(loader_names(loaders)).to_string()));
        }
        if !game_versions.is_empty() {
            params.push(("game_versions", json!(game_versions).to_string()));
        }
        let request = self
            .http
            .get(self.endpoint(&["project", id_or_slug, "version"])?)
            .query(&params);
        self.send(request, cancel).await
    }

    /// 由已安装文件的 SHA-512 识别远端发布版本。
    pub async fn lookup_versions_by_hashes(
        &self,
        sha512_hashes: &[String],
        cancel: CancellationToken,
    ) -> DmcResult<BTreeMap<String, ModrinthVersion>> {
        self.lookup(sha512_hashes, &["version_files"], json!({}), cancel)
            .await
    }

    /// 由已安装文件的 SHA-512 查询最新兼容更新。
    pub async fn lookup_latest_updates(
        &self,
        sha512_hashes: &[String],
        loaders: &[LoaderKind],
        game_versions: &[String],
        cancel: CancellationToken,
    ) -> DmcResult<BTreeMap<String, ModrinthVersion>> {
        self.lookup(
            sha512_hashes,
            &["version_files", "update"],
            json!({"loaders": loader_names(loaders), "game_versions": game_versions}),
            cancel,
        )
        .await
    }

    async fn lookup(
        &self,
        hashes: &[String],
        path: &[&str],
        mut fields: serde_json::Value,
        cancel: CancellationToken,
    ) -> DmcResult<BTreeMap<String, ModrinthVersion>> {
        check_cancel(&cancel)?;
        let mut versions = BTreeMap::new();
        for batch in hashes.chunks(100) {
            fields["algorithm"] = json!("sha512");
            fields["hashes"] = json!(batch);
            let request = self.http.post(self.endpoint(path)?).json(&fields);
            versions.extend(
                self.send::<BTreeMap<String, ModrinthVersion>>(request, cancel.clone())
                    .await?,
            );
        }
        Ok(versions)
    }

    fn endpoint(&self, path: &[&str]) -> DmcResult<Url> {
        let invalid = || DmcError::invalid_params("Invalid Modrinth API endpoint");
        let mut url = Url::parse(&self.base_url).map_err(|_| invalid())?;
        if !matches!(url.scheme(), "http" | "https")
            || url.host_str().is_none()
            || url.query().is_some()
            || url.fragment().is_some()
            || path.iter().any(|part| matches!(*part, "" | "." | ".."))
        {
            return Err(invalid());
        }
        url.path_segments_mut()
            .map_err(|_| invalid())?
            .pop_if_empty()
            .extend(path);
        Ok(url)
    }

    async fn send<T: DeserializeOwned>(
        &self,
        request: RequestBuilder,
        cancel: CancellationToken,
    ) -> DmcResult<T> {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(DmcError::cancelled("Modrinth request cancelled")),
            result = async {
                let response = request.send().await
                    .map_err(|err| sanitize_reqwest_error("Modrinth request", &err.without_url()))?;
                if response.status() == StatusCode::NOT_FOUND {
                    return Err(DmcError::not_found("Modrinth project or endpoint was not found"));
                }
                response.error_for_status()
                    .map_err(|err| sanitize_reqwest_error("Modrinth response", &err.without_url()))?
                    .json().await
                    .map_err(|err| sanitize_reqwest_error("Modrinth response", &err.without_url()))
            } => result,
        }
    }
}

fn loader_names(loaders: &[LoaderKind]) -> Vec<String> {
    loaders.iter().map(ToString::to_string).collect()
}

pub(super) fn nullable_text<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<String, D::Error> {
    Ok(Option::<String>::deserialize(deserializer)?.unwrap_or_default())
}

#[derive(Deserialize)]
pub(crate) struct SearchResponse {
    pub(crate) hits: Vec<ContentSearchHit>,
}

fn parse<T: DeserializeOwned>(response: &str) -> DmcResult<T> {
    serde_json::from_str(response)
        .map_err(|_| DmcError::invalid_params("Invalid Modrinth JSON response"))
}

/// 离线解析项目搜索响应。
pub fn parse_modrinth_search_response(response: &str) -> DmcResult<Vec<ContentSearchHit>> {
    Ok(parse::<SearchResponse>(response)?.hits)
}

/// 离线解析项目发布版本列表。
pub fn parse_modrinth_versions_response(response: &str) -> DmcResult<Vec<ModrinthVersion>> {
    parse(response)
}

/// 离线解析以文件哈希为键的版本查询响应。
pub fn parse_modrinth_hash_map(response: &str) -> DmcResult<BTreeMap<String, ModrinthVersion>> {
    parse(response)
}

/// 构造游戏版本、加载器、项目类型之间按 AND 组合的 facets。
pub fn build_modrinth_facets(req: &ContentSearchRequest) -> serde_json::Value {
    let mut filters = Vec::new();
    if let Some(version) = &req.mc_version {
        filters.push([format!("versions:{version}")]);
    }
    if let Some(loader) = req.loader {
        filters.push([format!("categories:{loader}")]);
    }
    if let Some(kind) = &req.project_type {
        filters.push([format!("project_type:{kind}")]);
    }
    json!(filters)
}

/// 使用精确 slug 查词典并在搜索命中上补全双语标题和百科链接。
pub fn enrich_hits_with_zh_index(db: &AppDb, hits: &mut [ContentSearchHit]) -> DmcResult<()> {
    for hit in hits {
        if let Some(url) = &mut hit.icon_url {
            *url = clean_public_url(url);
        }
        if let Some(row) = db.lookup_zh_mod_by_slug(&hit.slug)? {
            hit.title = format_bilingual_title(Some(&row.zh_name), &row.en_name);
            hit.mcmod_url = row.mcmod_id.map(mcmod_url);
        }
    }
    Ok(())
}

pub(crate) fn downloadable(file: &ModrinthFile) -> bool {
    file.filename.to_ascii_lowercase().ends_with(".jar")
        && crate::content::mods::mod_rel(&file.filename).is_ok()
        && file_hash(file, "sha512", 128).is_some()
        && url::Url::parse(&file.url).is_ok_and(|url| {
            url.scheme() == "https"
                && url.host_str() == Some("cdn.modrinth.com")
                && url.port().is_none()
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
        })
}

pub(crate) fn file_hash<'a>(
    file: &'a ModrinthFile,
    algorithm: &str,
    len: usize,
) -> Option<&'a str> {
    file.hashes
        .get(algorithm)
        .map(String::as_str)
        .filter(|h| h.len() == len && h.bytes().all(|b| b.is_ascii_hexdigit()))
}

pub(crate) fn primary_file(version: &ModrinthVersion) -> Option<&ModrinthFile> {
    let mut files = version.files.iter().filter(|file| downloadable(file));
    let first = files.next()?;
    let eligible = std::iter::once(first).chain(files);
    let mut primary = eligible.filter(|file| file.primary);
    match primary.next() {
        Some(file) if primary.next().is_none() => Some(file),
        None if version.files.iter().filter(|f| downloadable(f)).count() == 1 => Some(first),
        _ => None,
    }
}

pub(crate) fn download_items(
    files: &[ModrinthFile],
    staging_dir: &Path,
) -> DmcResult<Vec<DownloadItem>> {
    files
        .iter()
        .enumerate()
        .map(|(i, file)| {
            if !downloadable(file) {
                return Err(DmcError::invalid_params(
                    "Unsafe Modrinth download metadata",
                ));
            }
            let dest_path = staging_dir.join(i.to_string()).join(&file.filename);
            Ok(DownloadItem {
                url: file.url.clone(),
                asset_kind: AssetKind::Mod,
                dest_path,
                hash: file_hash(file, "sha256", 64)
                    .map(|h| HashSpec::Sha256(h.into()))
                    .or_else(|| file_hash(file, "sha1", 40).map(|h| HashSpec::Sha1(h.into()))),
                expected_size: Some(file.size),
                allow_mirrors: false,
            })
        })
        .collect()
}

fn public_file_url<'de, D: Deserializer<'de>>(value: D) -> Result<String, D::Error> {
    Ok(clean_public_url(&String::deserialize(value)?))
}

pub(crate) fn current_file<'a>(
    version: &'a ModrinthVersion,
    sha512: &str,
) -> Option<&'a ModrinthFile> {
    version.files.iter().find(|file| matches_hash(file, sha512))
}

pub(crate) fn matches_hash(file: &ModrinthFile, sha512: &str) -> bool {
    file_hash(file, "sha512", 128).is_some_and(|value| value.eq_ignore_ascii_case(sha512))
}

fn clean_public_url(raw: &str) -> String {
    let end = raw.find(['?', '#']).unwrap_or(raw.len());
    redact_url_userinfo(&raw[..end])
}
