//! 可取消的 Modrinth v2 市场请求、兼容过滤与响应解析。

use std::collections::BTreeMap;
#[path = "modrinth_query.rs"]
mod query;
#[path = "release_files.rs"]
mod release_files;
/// Modrinth 响应解析与查询过滤构造工具。
pub use query::{
    build_modrinth_facets, parse_modrinth_hash_map, parse_modrinth_search_response,
    parse_modrinth_versions_response, resolve_modrinth_index, SearchResponse,
};
/// 发布文件筛选、校验和暂存下载工具。
pub(crate) use release_files::{
    current_file, download_items, downloadable, file_hash, primary_file,
};

use reqwest::{Client, RequestBuilder, StatusCode, Url};
use schemars::JsonSchema;
use serde::de::{DeserializeOwned, Deserializer};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio_util::sync::CancellationToken;

use crate::error::{DmcError, DmcResult};
use crate::net::client::{redact_url_userinfo, sanitize_reqwest_error};
use crate::types::LoaderKind;

use super::{
    check_cancel, default_source_modrinth, default_true, ContentSearchHit, ContentSearchRequest,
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
    /// 项目公开图标地址。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_url: Option<String>,
}

/// 一个市场发布版本与可下载文件（Modrinth、CurseForge 与 BBSMC 统一视图）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ModrinthVersion {
    /// 远端版本/文件 ID。
    pub id: String,
    /// 所属项目 ID。
    #[serde(default)]
    pub project_id: String,
    /// 作者声明的版本号。
    #[serde(default)]
    pub version_number: String,
    /// 发布时刻，采用 ISO 8601。
    #[serde(default, deserialize_with = "nullable_text")]
    pub date_published: String,
    /// 明确声明兼容的 Minecraft 版本。
    #[serde(default)]
    pub game_versions: Vec<String>,
    /// 明确声明兼容的加载器。
    #[serde(default)]
    pub loaders: Vec<String>,
    /// 当前发布提供的文件。
    #[serde(default)]
    pub files: Vec<ModrinthFile>,
    /// 来源平台（`"modrinth"`、`"curseforge"` 或 `"bbsmc"`）。
    #[serde(default = "default_source_modrinth")]
    pub source: String,
    /// 是否允许第三方启动器直接下载（CurseForge 禁分发或 BBSMC 网盘链接时为 `false`）。
    #[serde(default = "default_true")]
    pub third_party_download_allowed: bool,
    /// 可选的官网版本页或网盘下载页地址（供手动下载指引）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub website_url: Option<String>,
}

/// 市场发布版本中的一个文件。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ModrinthFile {
    /// 远端给出的文件名。
    #[serde(default, deserialize_with = "nullable_text")]
    pub filename: String,
    /// 文件下载地址。
    #[serde(default, deserialize_with = "public_file_url")]
    pub url: String,
    /// 是否为该版本的主文件。
    #[serde(default)]
    pub primary: bool,
    /// 该文件大小（字节）。
    #[serde(default)]
    pub size: u64,
    /// 以算法为键的十六进制指纹。
    #[serde(default)]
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

    /// 根据文本、分类、排序与分页条件查询市场项目列表（含总数）。
    pub async fn search_projects_page(
        &self,
        req: &ContentSearchRequest,
        cancel: CancellationToken,
    ) -> DmcResult<SearchResponse> {
        check_cancel(&cancel)?;
        if req.limit == 0 {
            return Ok(SearchResponse::default());
        }
        let params = [
            ("query", req.query.clone()),
            ("facets", build_modrinth_facets(req).to_string()),
            ("index", resolve_modrinth_index(req).to_owned()),
            ("offset", req.offset.to_string()),
            ("limit", req.limit.min(100).to_string()),
        ];
        let request = self.http.get(self.endpoint(&["search"])?).query(&params);
        self.send::<SearchResponse>(request, cancel).await
    }

    /// 根据文本和兼容条件查询市场项目。
    pub async fn search_projects(
        &self,
        req: &ContentSearchRequest,
        cancel: CancellationToken,
    ) -> DmcResult<Vec<ContentSearchHit>> {
        Ok(self.search_projects_page(req, cancel).await?.hits)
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

    /// 批量按项目 ID 或 slug 获取项目详情（自动按 100 条分片，忽略不存在项）。
    pub async fn get_projects(
        &self,
        ids_or_slugs: &[String],
        cancel: CancellationToken,
    ) -> DmcResult<Vec<ModrinthProject>> {
        check_cancel(&cancel)?;
        let mut out = Vec::new();
        for batch in ids_or_slugs.chunks(100) {
            let req = self
                .http
                .get(self.endpoint(&["projects"])?)
                .query(&[("ids", json!(batch).to_string())]);
            out.extend(
                self.send::<Vec<ModrinthProject>>(req, cancel.clone())
                    .await?,
            );
        }
        Ok(out)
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

    pub(super) fn endpoint(&self, path: &[&str]) -> DmcResult<Url> {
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

/// 将远端空值作为空字符串处理。
pub(super) fn nullable_text<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<String, D::Error> {
    Ok(Option::<String>::deserialize(deserializer)?.unwrap_or_default())
}

fn public_file_url<'de, D: Deserializer<'de>>(value: D) -> Result<String, D::Error> {
    let raw = Option::<String>::deserialize(value)?.unwrap_or_default();
    let end = raw.find(['?', '#']).unwrap_or(raw.len());
    Ok(redact_url_userinfo(&raw[..end]))
}
