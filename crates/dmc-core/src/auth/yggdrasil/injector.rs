//! Yggdrasil 皮肤站元数据预取、Base64 编码与 `authlib-injector` 启动 JVM 参数预算保护。
//!
//! 启动前预先拉取皮肤站根接口 JSON 元数据并编码为 `-Dauthlibinjector.yggdrasil.prefetched=...` 可省去进游戏时的二次网络阻塞；
//! 同时严格限制参数长度不超过 `8 KiB`，防止超大公钥/皮肤域名列表撑爆 Windows `CreateProcessW` 的 32,767 字符命令行硬上限。

use std::path::Path;

use base64::{engine::general_purpose::STANDARD, Engine};
use reqwest::Response;
use url::Url;

use super::YggdrasilAuthProvider;
use crate::auth::{read_bytes_bounded, send, unexpected_status};
use crate::error::{DmcError, DmcResult};

/// 从 Yggdrasil 根接口读取原始 JSON 元数据的最大允许字节数（`64 KiB`）。
pub const MAX_METADATA_BYTES: usize = 64 * 1024;
/// `-Dauthlibinjector.yggdrasil.prefetched=...` 参数允许的最大字节/UTF-16 码元长度（`8 KiB`）。
pub const MAX_PREFETCHED_ARG_BYTES: usize = 8 * 1024;

/// 已完成 ALI 地址探测并缓存了根接口元数据的 Yggdrasil 服务器描述符。
#[derive(Clone)]
pub struct YggdrasilServer {
    pub(super) api_url: Url,
    prefetched: String,
}

impl YggdrasilServer {
    /// 返回规范化后的 Yggdrasil API 根地址。
    pub fn api_url(&self) -> &Url {
        &self.api_url
    }

    /// 返回标准 Base64 编码的预取服务器元数据 JSON 字符串。
    pub fn authlib_injector_prefetched(&self) -> &str {
        &self.prefetched
    }

    /// 生成外置登录所需的 `-javaagent` 与可选 `prefetched` JVM 启动参数列表。
    ///
    /// 当预取元数据过长超出 `MAX_PREFETCHED_ARG_BYTES` 时自动省略 `prefetched` 参数（`authlib-injector` 会在启动时自行在线拉取），
    /// 确保在 Windows 下绝不触发 32,767 UTF-16 字符的命令行溢出报错。
    pub fn jvm_args(&self, jar: &Path) -> DmcResult<Vec<String>> {
        let jar = jar
            .to_str()
            .filter(|path| {
                !path.is_empty() && !path.contains('=') && !path.chars().any(char::is_control)
            })
            .ok_or_else(|| DmcError::auth_failed("authlib-injector JAR 路径无效。"))?;
        let agent_arg = format!("-javaagent:{jar}={}", self.api_url);
        let prefetched_arg = format!("-Dauthlibinjector.yggdrasil.prefetched={}", self.prefetched);
        // 同时核对 UTF-8 字节数与 UTF-16 码元数，精准对齐 Linux/macOS 与 Windows `CreateProcessW` 两侧预算。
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
