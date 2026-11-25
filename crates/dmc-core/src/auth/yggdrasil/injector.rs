//! Yggdrasil 皮肤站元数据预取、Base64 编码与 `authlib-injector` 启动 JVM 参数预算保护。
//!
//! 启动前预先拉取皮肤站根接口 JSON 元数据并编码为 `-Dauthlibinjector.yggdrasil.prefetched=...` 可省去进游戏时的二次网络阻塞；
//! 同时严格限制参数长度不超过 `8 KiB`，防止超大公钥/皮肤域名列表撑爆 Windows `CreateProcessW` 的 32,767 字符命令行硬上限。

use std::path::Path;

use base64::{engine::general_purpose::STANDARD, Engine};
use reqwest::Response;
use serde::Serialize;
use serde_json::Value;
use url::{Host, Origin, Url};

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
    /// 发现完成后的最终 API 地址。
    pub(super) api_url: Url,
    submitted_origin: Origin,
    prefetched: String,
    display: ServerDisplayMetadata,
}

impl YggdrasilServer {
    /// 返回规范化后的 Yggdrasil API 根地址。
    pub fn api_url(&self) -> &Url {
        &self.api_url
    }

    /// 返回经过字段白名单筛选、可在界面展示的服务器元数据。
    pub fn display_metadata(&self) -> &ServerDisplayMetadata {
        &self.display
    }

    /// 指示探测是否改用了与用户提交地址不同的源。
    pub fn cross_origin_redirect(&self) -> bool {
        self.submitted_origin != self.api_url.origin()
    }

    /// 校验跨源探测已得到明确确认，检查成功后才可发送外置登录密码。
    pub(super) fn require_confirmed_origin(&self, confirmed: Option<&str>) -> DmcResult<()> {
        if self.cross_origin_redirect() {
            let resolved = self.api_url.origin().ascii_serialization();
            if confirmed.map(str::trim) != Some(&resolved) {
                return Err(DmcError::auth_failed(
                    "外置登录 API 使用了不同的源，请确认新地址后重试或直接填写最终 API 地址。",
                )
                .with_hint(format!("resolved_origin={resolved}")));
            }
        }
        Ok(())
    }

    /// 仅供测试检查用于 Java 代理的原始预取元数据。
    #[cfg(test)]
    pub(crate) fn authlib_injector_prefetched(&self) -> &str {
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
    /// 连接逐跳校验过的外置登录端点，查询服务端元数据。
    pub(super) async fn metadata_request(
        &self,
        submitted: &Url,
        api_url: &Url,
    ) -> DmcResult<Response> {
        send(
            self.endpoint_client(submitted, api_url)?
                .get(api_url.clone()),
            "外置登录元数据查询",
        )
        .await
    }
}

/// 在字节上限内读取并解析外置皮肤站根接口元数据。
pub(super) async fn metadata(
    submitted_origin: Origin,
    api_url: Url,
    response: Response,
) -> DmcResult<YggdrasilServer> {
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
    parse_metadata(submitted_origin, api_url, &bytes)
}

fn parse_metadata(
    submitted_origin: Origin,
    api_url: Url,
    bytes: &[u8],
) -> DmcResult<YggdrasilServer> {
    let json: Value = serde_json::from_slice(bytes)
        .ok()
        .filter(Value::is_object)
        .ok_or_else(|| {
            DmcError::auth_failed("外置登录服务器未返回有效的元数据，请检查 API 地址。")
        })?;
    Ok(YggdrasilServer {
        submitted_origin,
        api_url,
        prefetched: STANDARD.encode(bytes),
        display: ServerDisplayMetadata::from_json(&json),
    })
}

/// 皮肤站元数据中允许向界面返回的字段。
#[derive(Clone, Debug, Serialize)]
pub struct ServerDisplayMetadata {
    /// 皮肤站显示名称。
    pub server_name: Option<String>,
    /// 服务器实现名称。
    pub implementation_name: Option<String>,
    /// 已验证格式的皮肤域名列表。
    pub skin_domains: Vec<String>,
}

impl ServerDisplayMetadata {
    fn from_json(json: &Value) -> Self {
        let text = |field: &str| {
            json["meta"][field]
                .as_str()
                .filter(|s| s.len() <= 256 && !s.chars().any(char::is_control))
                .map(str::to_owned)
        };
        Self {
            server_name: text("serverName"),
            implementation_name: text("implementationName"),
            skin_domains: json["skinDomains"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter(|domain| {
                    domain.len() <= 253
                        && domain
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
                        && matches!(
                            Host::parse(domain.trim_start_matches('.')),
                            Ok(Host::Domain(_))
                        )
                })
                .take(32)
                .map(str::to_owned)
                .collect(),
        }
    }
}

#[cfg(test)]
#[path = "injector_tests.rs"]
mod tests;
