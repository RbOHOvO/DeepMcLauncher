//! Exercise the pin at connection time and fail closed before proxies can resolve a destination.

use super::*;
use dmc_core::{AppConfig, ErrorCode};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

async fn local_listener() -> Option<TcpListener> {
    match TcpListener::bind(("127.0.0.1", 0)).await {
        Ok(listener) => Some(listener),
        Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => {
            eprintln!("SKIP loopback connection check: sandbox denied socket bind");
            None
        }
        Err(err) => panic!("loopback bind failed: {err}"),
    }
}

async fn redirect_once(listener: TcpListener, location: &str) -> Vec<String> {
    let (stream, _) = listener.accept().await.unwrap();
    let mut lines = BufReader::new(stream).lines();
    let mut request = Vec::new();
    while let Some(line) = lines.next_line().await.unwrap() {
        if line.is_empty() {
            break;
        }
        request.push(line);
    }
    lines.into_inner().into_inner().write_all(format!(
        "HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    ).as_bytes()).await.unwrap();
    request
}

#[tokio::test]
async fn direct_hop_connects_to_supplied_address_keeps_host_and_stops_at_redirect() {
    let Some(listener) = local_listener().await else {
        return;
    };
    let addr = listener.local_addr().unwrap();
    let url = Url::parse(&format!(
        "http://pin-fixture.invalid:{}/initial",
        addr.port()
    ))
    .unwrap();
    // Feed a loopback pin directly into the transport fixture, after the production IP guard.
    let client = pinned_direct_client(&url, &[addr]).unwrap();
    let server = tokio::spawn(redirect_once(listener, "http://127.0.0.1/private"));
    let response = client.get(url.clone()).send().await.unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::FOUND);
    assert_eq!(response.url(), &url);
    let request = server.await.unwrap();
    assert!(request.iter().any(
        |line| line.eq_ignore_ascii_case(&format!("Host: pin-fixture.invalid:{}", addr.port()))
    ));
    let location = response.headers()[reqwest::header::LOCATION]
        .to_str()
        .unwrap();
    assert_eq!(
        validate_public_web_url(location).unwrap_err().code,
        ErrorCode::SandboxViolation
    );
}

#[tokio::test]
async fn direct_connector_uses_its_pin_and_fails_closed_for_every_other_name() {
    fn missing_pin(err: &reqwest::Error) -> bool {
        let mut cause = std::error::Error::source(err);
        while let Some(error) = cause {
            if error
                .to_string()
                .contains("web.fetch destination has no validated DNS pin")
            {
                return true;
            }
            cause = error.source();
        }
        false
    }
    // Port zero is unusable; neither the pinned nor the unpinned request needs a socket server.
    let target = Url::parse("http://only-pinned.invalid:0/").unwrap();
    let client = pinned_direct_client(&target, &["127.0.0.1:0".parse().unwrap()]).unwrap();
    let err = client
        .get("http://other.invalid:0/")
        .send()
        .await
        .unwrap_err();
    assert!(missing_pin(&err), "{err:?}");
    let err = client.get(target).send().await.unwrap_err();
    assert!(err.is_connect() && !missing_pin(&err), "{err:?}");
}

fn proxied(kind: ProxyKind, port: u16) -> AppCore {
    let mut cfg = AppConfig::default();
    cfg.network.proxy_kind = kind;
    cfg.network.proxy_host = Some("127.0.0.1".into());
    cfg.network.proxy_port = Some(port);
    AppCore::new(cfg)
}

#[tokio::test]
async fn proxy_rejects_internal_literals_internal_names_and_unpinnable_hostnames() {
    for kind in [ProxyKind::System, ProxyKind::Http, ProxyKind::Socks5] {
        let core = proxied(kind, 3128);
        let cancel = CancellationToken::new();
        for url in [
            "http://127.0.0.1/",
            "http://[fe80::1]/",
            "http://169.254.169.254/",
            "http://db/",
            "http://api.internal./",
            "http://public-name.example/",
        ] {
            let err = execute_web_fetch(&core, &json!({"url":url}), &cancel)
                .await
                .unwrap_err();
            assert_eq!(err.code, ErrorCode::SandboxViolation, "{kind:?}: {url}");
        }
        assert!(
            fetch_hop_client(&core, &Url::parse("http://1.1.1.1/").unwrap(), &cancel)
                .await
                .is_ok()
        );
    }
}

#[tokio::test]
async fn http_proxy_receives_public_literal_but_cannot_resolve_redirect() {
    let Some(listener) = local_listener().await else {
        return;
    };
    let core = proxied(ProxyKind::Http, listener.local_addr().unwrap().port());
    let server = tokio::spawn(redirect_once(listener, "http://redirect.example/second"));
    let err = execute_web_fetch(
        &core,
        &json!({"url":"http://1.1.1.1/first"}),
        &CancellationToken::new(),
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, ErrorCode::SandboxViolation);
    assert_eq!(
        server.await.unwrap()[0],
        "GET http://1.1.1.1/first HTTP/1.1"
    );
}
