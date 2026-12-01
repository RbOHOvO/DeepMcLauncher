//! Verify that one mixed, empty or non-public DNS answer fails validation for the entire hop.

use super::*;

#[test]
fn dns_answers_are_all_public_and_preserve_addresses_and_ports() {
    let allowed = [
        "1.1.1.1:8443".parse().unwrap(),
        "[2606:4700:4700::1111]:8443".parse().unwrap(),
    ];
    assert_eq!(checked_addresses(allowed).unwrap(), allowed);
    assert!(checked_addresses([]).is_err());
    for ip in [
        "127.0.0.1",
        "0.9.9.9",
        "10.0.0.5",
        "192.0.0.170",
        "::1",
        "::127.0.0.1",
        "::ffff:127.0.0.1",
        "64:ff9b::7f00:1",
        "2002:7f00:1::",
        "2001:db8::1",
        "fec0::1",
    ] {
        let private = SocketAddr::new(ip.parse().unwrap(), 8443);
        assert_eq!(
            checked_addresses([allowed[0], private]).unwrap_err().code,
            dmc_core::ErrorCode::SandboxViolation,
            "{ip}"
        );
    }
}

#[tokio::test]
async fn public_ip_literals_keep_the_exact_socket_address_without_dns() {
    let url = validate_public_web_url("https://[2606:4700:4700::1111]:8443/path").unwrap();
    assert_eq!(
        verify_dns_public(&NetClient::default(), &url, &CancellationToken::new())
            .await
            .unwrap(),
        ["[2606:4700:4700::1111]:8443".parse::<SocketAddr>().unwrap()]
    );
}
