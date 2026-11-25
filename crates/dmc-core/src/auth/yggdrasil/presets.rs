//! 常见第三方皮肤站预设、拖拽链接（`authlib-injector:yggdrasil-server:...`）解码与 ALI 自动寻址。
//!
//! 玩家既可直接选择内置预设（LittleSkin / Blessing Skin / Ely.by），也可把皮肤站网页上的「拖拽到启动器」按钮或首页网址粘贴进来：
//! 本模块会按 `X-Authlib-Injector-API-Location`（ALI）协议自动追踪最多 5 跳定位真实 API 地址，并逐跳强制校验 HTTPS 安全性。

use reqwest::header::LOCATION;
use tokio_util::sync::CancellationToken;
use url::Url;

use super::injector::metadata;
use super::{YggdrasilAuthProvider, YggdrasilServer};
use crate::auth::{cancellable, secure_endpoint};
use crate::error::{DmcError, DmcResult};

const LINK_PREFIX: &str = "authlib-injector:yggdrasil-server:";
const ALI_HEADER: &str = "x-authlib-injector-api-location";
const MAX_DISCOVERY_HOPS: usize = 5;

/// 内置常见合规皮肤站 Yggdrasil API 预设列表，供添加外置账号时一键填充。
pub const YGGDRASIL_PRESETS: &[YggdrasilPreset] = &[
    YggdrasilPreset {
        name: "LittleSkin",
        api_url: "https://littleskin.cn/api/yggdrasil",
    },
    YggdrasilPreset {
        name: "Blessing Skin",
        api_url: "https://skin.prinzeugen.net/api/yggdrasil",
    },
    YggdrasilPreset {
        name: "Ely.by",
        api_url: "https://account.ely.by/api/authlib-injector",
    },
];

/// 单个内置皮肤站预设项（显示名称与 HTTPS API 根地址）。
#[derive(Debug, Clone, Copy)]
pub struct YggdrasilPreset {
    /// 面向界面展示的皮肤站名称。
    pub name: &'static str,
    /// 皮肤站 Yggdrasil API 根地址。
    pub api_url: &'static str,
}

/// 解析皮肤站拖拽协议链接（`authlib-injector:yggdrasil-server:<percent-encoded-url>`）或直接输入的 API 地址。
///
/// 按 RFC 3986 仅做单次 `%XX` 百分号解码，严格保留路径中的字面 `+` 号（避免像表单解码那样误把 `+` 变成空格）。
pub fn parse_yggdrasil_url(input: &str) -> DmcResult<Url> {
    let input = input.trim();
    let Some(encoded) = input.strip_prefix(LINK_PREFIX) else {
        return parse_endpoint(input);
    };
    let mut bytes = Vec::with_capacity(encoded.len());
    let mut input = encoded.as_bytes().iter().copied();
    while let Some(byte) = input.next() {
        if byte == b'%' {
            let hex_digit = |byte: u8| char::from(byte).to_digit(16).map(|value| value as u8);
            let high = input.next().and_then(hex_digit).ok_or_else(invalid_url)?;
            let low = input.next().and_then(hex_digit).ok_or_else(invalid_url)?;
            bytes.push((high << 4) | low);
        } else {
            bytes.push(byte);
        }
    }
    parse_endpoint(std::str::from_utf8(&bytes).map_err(|_| invalid_url())?)
}

/// 解析并校验外置登录 API 地址与协议。
pub(super) fn parse_endpoint(input: &str) -> DmcResult<Url> {
    let url = Url::parse(input).map_err(|_| invalid_url())?;
    check_endpoint(&url)?;
    Ok(url)
}

fn check_endpoint(url: &Url) -> DmcResult<()> {
    if secure_endpoint(url) && url.query().is_none() {
        Ok(())
    } else {
        Err(invalid_url())
    }
}

fn invalid_url() -> DmcError {
    DmcError::auth_failed(
        "外置登录地址无效，请填写 HTTPS API 地址或粘贴有效的 authlib-injector 链接。",
    )
}

impl YggdrasilAuthProvider {
    /// 根据玩家粘贴的皮肤站网址或拖拽链接执行 ALI 自动探测并预取服务器元数据（上限 `MAX_DISCOVERY_HOPS` 跳，逐跳强验 HTTPS）。
    pub async fn discover(
        &self,
        input: &str,
        cancel: CancellationToken,
    ) -> DmcResult<YggdrasilServer> {
        cancellable(&cancel, async {
            let initial = parse_yggdrasil_url(input)?;
            let mut api_url = initial.clone();
            for _ in 0..=MAX_DISCOVERY_HOPS {
                let response = self.metadata_request(&initial, &api_url).await?;
                let header = if response.status().is_redirection() {
                    response.headers().get(LOCATION)
                } else {
                    response.headers().get(ALI_HEADER)
                };
                if let Some(location) = header {
                    let next = api_url
                        .join(location.to_str().map_err(|_| invalid_url())?)
                        .map_err(|_| invalid_url())?;
                    check_endpoint(&next)?;
                    if next != api_url {
                        api_url = next;
                        continue;
                    }
                }
                return metadata(initial.origin(), api_url, response).await;
            }
            Err(DmcError::auth_failed(
                "外置登录 API 地址跳转次数过多，请直接填写 API 地址。",
            ))
        })
        .await
    }
}
