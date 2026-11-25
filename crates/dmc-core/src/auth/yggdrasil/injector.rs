//! Fetches and encodes Yggdrasil metadata for the authlib-injector JVM arguments.

use std::path::Path;

use base64::{engine::general_purpose::STANDARD, Engine};
use reqwest::Response;
use url::Url;

use super::YggdrasilAuthProvider;
use crate::auth::{send, unexpected_status};
use crate::error::{DmcError, DmcResult};

const MAX_METADATA_BYTES: usize = 64 * 1024;

#[derive(Clone)]
pub struct YggdrasilServer {
    pub(super) api_url: Url,
    prefetched: String,
}

impl YggdrasilServer {
    pub fn api_url(&self) -> &Url {
        &self.api_url
    }

    pub fn authlib_injector_prefetched(&self) -> &str {
        &self.prefetched
    }

    /// Returns individual process arguments, including any spaces in the JAR path.
    pub fn jvm_args(&self, jar: &Path) -> DmcResult<Vec<String>> {
        let jar = jar
            .to_str()
            .filter(|path| {
                !path.is_empty() && !path.contains('=') && !path.chars().any(char::is_control)
            })
            .ok_or_else(|| DmcError::auth_failed("authlib-injector JAR 路径无效。"))?;
        Ok(vec![
            format!("-javaagent:{jar}={}", self.api_url),
            format!("-Dauthlibinjector.yggdrasil.prefetched={}", self.prefetched),
        ])
    }
}

impl YggdrasilAuthProvider {
    pub(super) async fn metadata_request(&self, api_url: &Url) -> DmcResult<Response> {
        send(self.client.get(api_url.clone()), "外置登录元数据查询").await
    }
}

pub(super) async fn metadata(api_url: Url, mut response: Response) -> DmcResult<YggdrasilServer> {
    if !response.status().is_success() {
        return Err(unexpected_status("外置登录元数据查询", response.status()));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| DmcError::network("读取外置登录元数据失败，请检查网络。"))?
    {
        if bytes.len() + chunk.len() > MAX_METADATA_BYTES {
            return Err(DmcError::auth_failed("外置登录服务器返回的元数据过大。"));
        }
        bytes.extend_from_slice(&chunk);
    }
    if !serde_json::from_slice::<serde_json::Value>(&bytes).is_ok_and(|value| value.is_object()) {
        return Err(DmcError::auth_failed(
            "外置登录服务器未返回有效的元数据，请检查 API 地址。",
        ));
    }
    Ok(YggdrasilServer {
        api_url,
        prefetched: STANDARD.encode(bytes),
    })
}
