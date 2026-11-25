//! Fetches and encodes Yggdrasil metadata for `authlib-injector` JVM arguments.
//! 外置登录元数据预取与参数预算守卫：超过 8 KiB 自动省略 `prefetched` 以避开 Windows 32,767 字符命令行上限。

use std::path::Path;

use base64::{engine::general_purpose::STANDARD, Engine};
use reqwest::Response;
use url::Url;

use super::YggdrasilAuthProvider;
use crate::auth::{read_bytes_bounded, send, unexpected_status};
use crate::error::{DmcError, DmcResult};

/// Maximum accepted raw JSON metadata size fetched from a Yggdrasil root endpoint (64 KiB).
pub const MAX_METADATA_BYTES: usize = 64 * 1024;
/// Maximum byte/UTF-16 length allowed for `-Dauthlibinjector.yggdrasil.prefetched=...` (8 KiB, A21).
pub const MAX_PREFETCHED_ARG_BYTES: usize = 8 * 1024;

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

    /// Returns individual process arguments, omitting optional `prefetched` when it exceeds
    /// [`MAX_PREFETCHED_ARG_BYTES`] so Windows `CreateProcessW` (32,767 chars) never overflows (A21).
    pub fn jvm_args(&self, jar: &Path) -> DmcResult<Vec<String>> {
        let jar = jar
            .to_str()
            .filter(|path| {
                !path.is_empty() && !path.contains('=') && !path.chars().any(char::is_control)
            })
            .ok_or_else(|| DmcError::auth_failed("authlib-injector JAR 路径无效。"))?;
        let agent_arg = format!("-javaagent:{jar}={}", self.api_url);
        let prefetched_arg = format!("-Dauthlibinjector.yggdrasil.prefetched={}", self.prefetched);
        if prefetched_arg.len() <= MAX_PREFETCHED_ARG_BYTES
            && prefetched_arg.encode_utf16().count() <= MAX_PREFETCHED_ARG_BYTES
        {
            Ok(vec![agent_arg, prefetched_arg])
        } else {
            Ok(vec![agent_arg])
        }
    }
}

impl YggdrasilAuthProvider {
    pub(super) async fn metadata_request(&self, api_url: &Url) -> DmcResult<Response> {
        send(
            self.http_client().get(api_url.clone()),
            "外置登录元数据查询",
        )
        .await
    }
}

pub(super) async fn metadata(api_url: Url, response: Response) -> DmcResult<YggdrasilServer> {
    if !response.status().is_success() {
        return Err(unexpected_status("外置登录元数据查询", response.status()));
    }
    let bytes = read_bytes_bounded(
        response,
        MAX_METADATA_BYTES,
        "读取外置登录元数据失败，请检查网络。",
        "外置登录服务器返回的元数据过大。",
    )
    .await?;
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
