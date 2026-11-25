//! Known skin servers, drag-and-drop URL parsing and API location discovery.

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

#[derive(Debug, Clone, Copy)]
pub struct YggdrasilPreset {
    pub name: &'static str,
    pub api_url: &'static str,
}

/// Parse a drag/paste link or an explicit Yggdrasil API URL. Decode the link once, preserving '+'.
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
    pub async fn discover(
        &self,
        input: &str,
        cancel: CancellationToken,
    ) -> DmcResult<YggdrasilServer> {
        cancellable(&cancel, async {
            let mut api_url = parse_yggdrasil_url(input)?;
            for _ in 0..=MAX_DISCOVERY_HOPS {
                let response = self.metadata_request(&api_url).await?;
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
                return metadata(api_url, response).await;
            }
            Err(DmcError::auth_failed(
                "外置登录 API 地址跳转次数过多，请直接填写 API 地址。",
            ))
        })
        .await
    }
}
