//! 可取消的 CurseForge v1 市场客户端，支持加密密钥鉴权、多分区搜索、文件解析与整合包批量反查。

#[path = "curseforge_map.rs"]
mod map;
#[path = "curseforge_search.rs"]
mod search;
#[path = "curseforge_types.rs"]
mod types;

use std::collections::BTreeMap;
use std::fmt;

use reqwest::header::{HeaderValue, ACCEPT};
use reqwest::{Client, RequestBuilder, StatusCode, Url};
use serde::de::DeserializeOwned;
use serde_json::json;
use tokio_util::sync::CancellationToken;

use crate::error::{DmcError, DmcResult};
use crate::net::client::sanitize_reqwest_error;
use crate::types::{LoaderKind, RedactedSecret};

use super::modrinth::ModrinthVersion;
use super::{check_cancel, ContentSearchHit};

pub use map::{
    category_id_for, class_id_for_type, mod_loader_type, parse_curseforge_files_response,
    parse_curseforge_search_response, project_type_for_class_id, resolve_curseforge_sort,
    split_game_versions_and_loaders, CF_CLASS_DATAPACK, CF_CLASS_MOD, CF_CLASS_MODPACK,
    CF_CLASS_RESOURCEPACK, CF_CLASS_SHADER, CURSEFORGE_MINECRAFT_GAME_ID,
};
use map::{map_file_to_version, map_mod_to_hit, sanitize_public_url};
pub use types::{
    is_prefixed_curseforge_id, is_valid_curseforge_download_url, parse_curseforge_id,
    third_party_distribution_disabled_error, CurseForgeProject, CurseForgeResolvedFile,
};
use types::{CfEnvelope, CfFile, CfFingerprintResponse, CfMod};

/// CurseForge v1 正式 API 根地址。
pub const CURSEFORGE_API_BASE_URL: &str = "https://api.curseforge.com/v1";
/// MCIM 零密钥 CurseForge v1 国内加速镜像根地址。
pub const MCIM_CURSEFORGE_API_BASE_URL: &str = "https://mod.mcimirror.top/curseforge/v1";
/// CurseForge API Key 在 `credentials.enc` 中的存储键名。
pub const CURSEFORGE_API_KEY_VAULT_ID: &str = "content:curseforge_api_key";
/// CurseForge API Key 的环境变量兜底名称。
pub const CURSEFORGE_API_KEY_ENV: &str = "DMC_CURSEFORGE_API_KEY";

const MAX_CF_PAGE_SIZE: usize = 50;

/// CurseForge v1 API 客户端（支持官方密钥与 MCIM 无密钥镜像，`Debug` 绝不暴露密钥明文，守住 INV-04）。
#[derive(Clone)]
pub struct CurseForgeClient {
    http: Client,
    base_url: String,
    api_key: Option<RedactedSecret>,
}

impl fmt::Debug for CurseForgeClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CurseForgeClient")
            .field("base_url", &self.base_url)
            .field("api_key", &self.api_key)
            .finish_non_exhaustive()
    }
}

impl CurseForgeClient {
    /// 使用正式 API 根地址构造客户端。
    pub fn new(http: Client, api_key: RedactedSecret) -> Self {
        Self::with_base_url(http, CURSEFORGE_API_BASE_URL, api_key)
    }

    /// 使用 MCIM 零密钥国内镜像构造客户端（无需官方 API Key）。
    pub fn new_mcim_mirror(http: Client) -> Self {
        Self::with_base_url_anonymous(http, MCIM_CURSEFORGE_API_BASE_URL)
    }

    /// 使用自定义 API 根地址构造带密钥客户端（用于离线测试）。
    pub fn with_base_url(
        http: Client,
        base_url: impl Into<String>,
        api_key: RedactedSecret,
    ) -> Self {
        Self {
            http,
            base_url: base_url.into(),
            api_key: Some(api_key),
        }
    }

    /// 使用自定义 API 根地址构造无密钥镜像客户端（用于离线测试与 MCIM）。
    pub fn with_base_url_anonymous(http: Client, base_url: impl Into<String>) -> Self {
        Self {
            http,
            base_url: base_url.into(),
            api_key: None,
        }
    }

    /// 返回当前客户端是否处于无密钥镜像模式。
    pub fn is_mirror(&self) -> bool {
        self.api_key.is_none()
    }

    /// 按数字项目 ID 获取 CurseForge 项目详情。
    pub async fn get_mod(
        &self,
        mod_id: u64,
        cancel: CancellationToken,
    ) -> DmcResult<CurseForgeProject> {
        check_cancel(&cancel)?;
        let id = mod_id.to_string();
        let request = self.http.get(self.endpoint(&["mods", &id])?);
        let env: CfEnvelope<CfMod> = self.send(request, cancel).await?;
        let m = env.data;
        Ok(CurseForgeProject {
            id: m.id,
            slug: m.slug,
            title: m.name,
            project_type: project_type_for_class_id(m.class_id).to_owned(),
            description: m.summary,
            website_url: m
                .links
                .and_then(|l| l.website_url)
                .map(|u| sanitize_public_url(&u))
                .filter(|u| u.starts_with("https://")),
            icon_url: m
                .logo
                .and_then(|l| l.thumbnail_url.or(l.url))
                .map(|u| sanitize_public_url(&u))
                .filter(|u| u.starts_with("https://")),
            allow_distribution: m.allow_mod_distribution.unwrap_or(true),
        })
    }

    /// 按 `zh_mod_index` 提供的 CurseForge ID 批量拉取项目列表。
    pub async fn get_mods_by_ids(
        &self,
        mod_ids: &[u64],
        cancel: CancellationToken,
    ) -> DmcResult<Vec<ContentSearchHit>> {
        check_cancel(&cancel)?;
        if mod_ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        for chunk in mod_ids.chunks(50) {
            let request = self
                .http
                .post(self.endpoint(&["mods"])?)
                .json(&json!({ "modIds": chunk }));
            let env: CfEnvelope<Vec<CfMod>> = self.send(request, cancel.clone()).await?;
            for item in env.data {
                let fallback = project_type_for_class_id(item.class_id);
                out.push(map_mod_to_hit(item, fallback));
            }
        }
        Ok(out)
    }

    /// 列出项目的发布文件并转为统一版本模型（支持游戏版本和加载器过滤）。
    pub async fn list_mod_files(
        &self,
        mod_id: u64,
        loaders: &[LoaderKind],
        game_versions: &[String],
        project_website_url: Option<&str>,
        cancel: CancellationToken,
    ) -> DmcResult<Vec<ModrinthVersion>> {
        check_cancel(&cancel)?;
        let id = mod_id.to_string();
        let mut params = vec![("pageSize", MAX_CF_PAGE_SIZE.to_string())];
        if game_versions.len() == 1 {
            let gv = game_versions[0].trim();
            if !gv.is_empty() {
                params.push(("gameVersion", gv.to_owned()));
            }
        }
        if loaders.len() == 1 {
            if let Some(loader_id) = mod_loader_type(loaders[0]) {
                params.push(("modLoaderType", loader_id.to_string()));
            }
        }
        let request = self
            .http
            .get(self.endpoint(&["mods", &id, "files"])?)
            .query(&params);
        let env: CfEnvelope<Vec<CfFile>> = self.send(request, cancel).await?;
        let mut versions: Vec<ModrinthVersion> = env
            .data
            .into_iter()
            .filter(|f| f.is_available.unwrap_or(true))
            .map(|f| map_file_to_version(f, project_website_url))
            .collect();
        if !game_versions.is_empty() {
            versions.retain(|v| {
                v.game_versions
                    .iter()
                    .any(|gv| game_versions.iter().any(|want| want == gv))
            });
        }
        if !loaders.is_empty() {
            let allowed: Vec<String> = loaders.iter().map(ToString::to_string).collect();
            versions
                .retain(|v| v.loaders.is_empty() || v.loaders.iter().any(|l| allowed.contains(l)));
        }
        Ok(versions)
    }

    /// 按文件 ID 列表批量解析 CurseForge 文件元数据（用于 CurseForge 整合包自动下载）。
    pub async fn get_files_by_ids(
        &self,
        file_ids: &[u64],
        cancel: CancellationToken,
    ) -> DmcResult<Vec<CurseForgeResolvedFile>> {
        check_cancel(&cancel)?;
        if file_ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut resolved = Vec::new();
        for chunk in file_ids.chunks(100) {
            let request = self
                .http
                .post(self.endpoint(&["mods", "files"])?)
                .json(&json!({ "fileIds": chunk }));
            let env: CfEnvelope<Vec<CfFile>> = self.send(request, cancel.clone()).await?;
            for file in env.data {
                if !file.is_available.unwrap_or(true) {
                    continue;
                }
                let sha1 = file
                    .hashes
                    .iter()
                    .find(|h| {
                        h.algo == 1
                            && h.value.len() == 40
                            && h.value.bytes().all(|b| b.is_ascii_hexdigit())
                    })
                    .map(|h| h.value.to_ascii_lowercase());
                let download_url = file
                    .download_url
                    .as_deref()
                    .map(str::trim)
                    .filter(|u| !u.is_empty())
                    .map(sanitize_public_url)
                    .filter(|u| is_valid_curseforge_download_url(u));
                resolved.push(CurseForgeResolvedFile {
                    mod_id: file.mod_id,
                    file_id: file.id,
                    file_name: file.file_name,
                    download_url,
                    file_length: file.file_length,
                    sha1,
                });
            }
        }
        Ok(resolved)
    }

    /// 按 CurseForge MurmurHash2 文件指纹批量反查对应的项目 ID（`fingerprint -> mod_id`）。
    pub async fn match_fingerprints(
        &self,
        fingerprints: &[u32],
        cancel: CancellationToken,
    ) -> DmcResult<BTreeMap<u32, u64>> {
        check_cancel(&cancel)?;
        if fingerprints.is_empty() {
            return Ok(BTreeMap::new());
        }
        let mut matched = BTreeMap::new();
        for chunk in fingerprints.chunks(100) {
            let request = self
                .http
                .post(self.endpoint(&["fingerprints", "432"])?)
                .json(&json!({ "fingerprints": chunk }));
            let env: CfEnvelope<CfFingerprintResponse> = self.send(request, cancel.clone()).await?;
            for item in env.data.exact_matches {
                matched.insert(item.file.file_fingerprint, item.id);
            }
        }
        Ok(matched)
    }

    fn endpoint(&self, path: &[&str]) -> DmcResult<Url> {
        let invalid = || DmcError::invalid_params("Invalid CurseForge API endpoint");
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
        let mut request = request.header(ACCEPT, "application/json");
        if let Some(api_key) = &self.api_key {
            let header_val = HeaderValue::from_str(api_key.expose_secret())
                .map_err(|_| DmcError::auth_failed("CurseForge API Key 包含非法字符。"))?;
            request = request.header("x-api-key", header_val);
        }
        let is_mirror = self.api_key.is_none();
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(DmcError::cancelled("CurseForge request cancelled")),
            result = async {
                let response = request.send().await
                    .map_err(|err| sanitize_reqwest_error("CurseForge request", &err.without_url()))?;
                match response.status() {
                    StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN if !is_mirror => {
                        return Err(DmcError::auth_failed("CurseForge API Key 无效或无访问权限。")
                            .with_hint("请前往「设置 → 下载网络」核对并更新 CurseForge API Key。"));
                    }
                    StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
                        return Err(DmcError::network("CurseForge 镜像服务暂时拒绝访问。"));
                    }
                    StatusCode::NOT_FOUND => return Err(DmcError::not_found("CurseForge 项目或文件不存在。")),
                    _ => {}
                }
                response.error_for_status()
                    .map_err(|err| sanitize_reqwest_error("CurseForge response", &err.without_url()))?
                    .json().await
                    .map_err(|err| sanitize_reqwest_error("CurseForge response", &err.without_url()))
            } => result,
        }
    }
}
