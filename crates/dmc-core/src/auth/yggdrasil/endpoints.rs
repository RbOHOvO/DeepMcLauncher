//! 限制外置皮肤站发现与鉴权请求的连接范围，阻止公网站点跳转到本地网络。

use std::io;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::Client;
use url::{Host, Url};

use super::YggdrasilAuthProvider;
use crate::auth::auth_client;
use crate::{DmcError, DmcResult};

struct PublicResolver;

impl Resolve for PublicResolver {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            let addresses: Vec<_> = tokio::net::lookup_host((name.as_str(), 0)).await?.collect();
            if addresses.is_empty() || addresses.iter().any(|addr| restricted_ip(addr.ip())) {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "外置登录域名解析结果包含本地或非公开地址。",
                )
                .into());
            }
            Ok(Box::new(addresses.into_iter()) as Addrs)
        })
    }
}

/// 创建直连客户端，在连接使用 DNS 解析结果前校验所有候选地址。
pub(super) fn guarded_public_client() -> DmcResult<Client> {
    // HTTP CONNECT 与远程 SOCKS DNS 由代理解析目标，无法保证使用本机核验过的地址。
    auth_client(
        Client::builder()
            .no_proxy()
            .connect_timeout(Duration::from_secs(15))
            .user_agent(concat!("DeepMinecraft/", env!("CARGO_PKG_VERSION")))
            .dns_resolver(Arc::new(PublicResolver)),
    )
}

fn restricted_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [a, b, c, _] = ip.octets();
            a == 0
                || ip.is_loopback()
                || (a == 100 && b & 0xc0 == 64)
                || (a == 198 && matches!(b, 18 | 19))
                || matches!(
                    [a, b, c],
                    [192, 0, 0 | 2] | [192, 88, 99] | [198, 51, 100] | [203, 0, 113]
                )
                || a >= 240
                || ip.is_private()
                || ip.is_link_local()
                || ip.is_multicast()
        }
        IpAddr::V6(ip) => {
            if let Some(mapped) = ip.to_ipv4_mapped() {
                return restricted_ip(mapped.into());
            }

            let [a, b, c, d, e, f, g, h] = ip.segments();
            // 当前全球单播分配位于 2000::/3。范围外也包含本地地址与两种 NAT64 前缀。
            a & 0xe000 != 0x2000
                || matches!([a, b], [0x2001, 0xdb8] | [0x3fff, 0..=0x0fff])
                || a == 0x2002
                || (a == 0x2001
                    && b < 0x0200
                    && !matches!(
                        [b, c, d, e, f, g, h],
                        [1, 0, 0, 0, 0, 0, 1..=3] | [3, ..] | [4, 0x0112, ..] | [0x20..=0x3f, ..]
                    ))
        }
    }
}

fn restricted_host(url: &Url) -> bool {
    match url.host() {
        Some(Host::Ipv4(ip)) => restricted_ip(ip.into()),
        Some(Host::Ipv6(ip)) => restricted_ip(ip.into()),
        Some(Host::Domain(domain)) => {
            let domain = domain.trim_end_matches('.');
            domain == "localhost" || domain.ends_with(".localhost")
        }
        None => true,
    }
}

fn permits_local_access(initial: &Url, next: &Url) -> DmcResult<bool> {
    if !restricted_host(next) {
        return Ok(false);
    }
    if initial.host() == next.host() {
        return Ok(true);
    }
    Err(DmcError::auth_failed(
        "外置登录 API 跳转到了本地或非公开地址。",
    ))
}

impl YggdrasilAuthProvider {
    /// 为该探测目标选择客户端，公网域名由实际连接使用的解析器校验。
    pub(super) fn endpoint_client(&self, initial: &Url, next: &Url) -> DmcResult<Client> {
        if permits_local_access(initial, next)? {
            Ok(self.http_client())
        } else {
            Ok(self.public_client.clone())
        }
    }
}

#[cfg(test)]
#[path = "endpoints_tests.rs"]
mod tests;
