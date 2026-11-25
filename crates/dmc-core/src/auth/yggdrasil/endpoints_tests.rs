//! 外置服务发现的公私网边界检查。

use super::*;

#[test]
fn public_yggdrasil_hops_reject_private_link_local_and_loopback_destinations() {
    let public = Url::parse("https://skins.example.org/api").unwrap();
    for target in [
        "http://127.0.0.1:9876/api",
        "https://127.12.34.56",
        "https://169.254.169.254",
        "https://192.168.1.1",
        "https://10.1.2.3",
        "https://172.20.1.2",
        "https://[::1]",
        "https://[::ffff:127.0.0.1]",
        "https://[fd00::2]",
        "https://[fe80::3]",
        "https://[::]",
        "https://0.0.0.0",
        "https://localhost.",
        "https://100.64.0.1",
        "https://100.127.255.254",
        "https://[::ffff:100.64.0.1]",
        "https://198.18.0.1",
        "https://198.19.255.254",
        "https://192.0.2.1",
        "https://198.51.100.1",
        "https://203.0.113.1",
        "https://224.0.0.1",
        "https://240.0.0.1",
        "https://255.255.255.255",
    ] {
        let hop = public.join(target).unwrap();
        assert!(permits_local_access(&public, &hop).is_err(), "{target}");
    }
    let local = Url::parse("http://127.0.0.1:9876/api").unwrap();
    assert!(permits_local_access(&local, &local.join("/v2").unwrap()).unwrap());
    assert!(!permits_local_access(&public, &public).unwrap());
}

#[tokio::test]
async fn yggdrasil_connection_resolver_rejects_local_dns_resolution() {
    let expected_local = "localhost".parse().unwrap();
    assert!(PublicResolver.resolve(expected_local).await.is_err());
}

#[test]
fn yggdrasil_blocks_non_global_and_translation_ranges() {
    for ip in [
        "0.1.2.3",
        "192.0.0.9",
        "192.88.99.2",
        "::ffff:0.1.2.3",
        "64:ff9b::808:808",
        "64:ff9b:1::1",
        "100::1",
        "100:0:0:1::1",
        "2001:2::1",
        "2001:db8::1",
        "3fff::1",
        "5f00::1",
    ] {
        assert!(restricted_ip(ip.parse().unwrap()), "{ip}");
    }
    for ip in ["8.8.8.8", "::ffff:8.8.8.8", "2001:4860::1", "2001:3::1"] {
        assert!(!restricted_ip(ip.parse().unwrap()), "{ip}");
    }
}
