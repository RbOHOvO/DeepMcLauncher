//! Validate each web destination and return the exact public addresses permitted for that hop.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use dmc_core::net::NetClient;
use dmc_core::{DmcError, DmcResult};
use tokio_util::sync::CancellationToken;
use url::{Host, Url};

/// 校验 URL 为允许访问的公网 HTTP(S) 地址，阻断回环、内网、链路本地与凭据 URL。
pub(crate) fn validate_public_web_url(raw: &str) -> DmcResult<Url> {
    let url = Url::parse(raw.trim()).map_err(|_| DmcError::invalid_params("无效的网页 URL。"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(DmcError::sandbox_violation(
            "仅允许访问 http:// 或 https:// 网页。",
        ));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(DmcError::sandbox_violation(
            "网页 URL 不允许包含用户名或密码。",
        ));
    }
    match url.host() {
        Some(Host::Domain(domain)) if is_blocked_hostname(domain) => {
            return Err(DmcError::sandbox_violation("禁止访问本机或内网域名。"));
        }
        Some(Host::Ipv4(ip)) => validate_ip(ip.into())?,
        Some(Host::Ipv6(ip)) => validate_ip(ip.into())?,
        Some(Host::Domain(_)) => {}
        None => return Err(DmcError::invalid_params("网页 URL 缺少主机名。")),
    }
    Ok(url)
}

pub(super) async fn verify_dns_public(
    net: &NetClient,
    url: &Url,
    cancel: &CancellationToken,
) -> DmcResult<Vec<SocketAddr>> {
    let port = url
        .port_or_known_default()
        .ok_or_else(|| DmcError::invalid_params("网页 URL 缺少端口。"))?;
    let resolve = async {
        match url.host() {
            Some(Host::Ipv4(ip)) => checked_addresses([SocketAddr::new(ip.into(), port)]),
            Some(Host::Ipv6(ip)) => checked_addresses([SocketAddr::new(ip.into(), port)]),
            Some(Host::Domain(host)) => {
                let ips = net.resolve_via_doh(host, cancel).await?;
                if !ips.is_empty() {
                    return checked_addresses(
                        ips.into_iter().map(|ip| SocketAddr::new(ip.into(), port)),
                    );
                }
                let addrs = tokio::net::lookup_host((host, port))
                    .await
                    .map_err(|_| DmcError::network("目标域名解析失败。"))?;
                checked_addresses(addrs)
            }
            None => Err(DmcError::invalid_params("网页 URL 缺少主机名。")),
        }
    };
    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(DmcError::cancelled("已取消网页读取。")),
        res = tokio::time::timeout(Duration::from_secs(5), resolve) =>
            res.map_err(|_| DmcError::network("域名解析超时。"))?,
    }
}

fn checked_addresses(addrs: impl IntoIterator<Item = SocketAddr>) -> DmcResult<Vec<SocketAddr>> {
    let mut public = Vec::new();
    for addr in addrs {
        validate_ip(addr.ip())?;
        public.push(addr);
    }
    if public.is_empty() {
        return Err(DmcError::network("目标域名未返回有效 IP 地址。"));
    }
    Ok(public)
}

fn is_blocked_hostname(host: &str) -> bool {
    let host = host.trim_end_matches('.');
    !host.contains('.')
        || [
            ".localhost",
            ".local",
            ".internal",
            ".lan",
            ".home",
            ".corp",
            ".home.arpa",
        ]
        .iter()
        .any(|suffix| host.ends_with(suffix))
        || host == "home.arpa"
}

fn validate_ip(ip: IpAddr) -> DmcResult<()> {
    let blocked = match ip {
        IpAddr::V4(v4) => is_private_v4(v4),
        IpAddr::V6(v6) => is_private_v6(v6),
    };
    if blocked {
        return Err(DmcError::sandbox_violation(
            "目标地址位于本机、保留或私有网段，已拦截。",
        ));
    }
    Ok(())
}

fn is_private_v4(v4: Ipv4Addr) -> bool {
    let [a, b, c, _] = v4.octets();
    v4.is_loopback()
        || v4.is_private()
        || v4.is_link_local()
        || v4.is_documentation()
        || a == 0
        || a >= 224
        || (a == 100 && (64..128).contains(&b))
        || (a == 198 && (b == 18 || b == 19))
        || (a == 192 && ((b == 0 && c == 0) || (b == 88 && c == 99)))
}

fn is_private_v6(v6: Ipv6Addr) -> bool {
    if let Some(v4) = v6.to_ipv4_mapped() {
        return is_private_v4(v4);
    }
    let [a, b, ..] = v6.segments();
    // Public unicast only. Exclude special-purpose, transition and documentation prefixes.
    !(0x2000..0x4000).contains(&a)
        || (a == 0x2001 && (b < 0x0200 || b == 0x0db8))
        || a == 0x2002
        || (a == 0x3fff && b < 0x1000)
}

#[cfg(test)]
mod tests;
