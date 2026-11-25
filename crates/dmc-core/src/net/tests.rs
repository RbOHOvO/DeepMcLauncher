//! Unit tests for `net::client`, `net::doh`, `net::limiter`, `net::proxy`, and `net::mirrors`.

use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::routing::get;
use axum::{Json, Router};
use tokio_util::sync::CancellationToken;

use crate::net::{
    normalize_polite_user_agent, redact_url_userinfo, BandwidthLimiter, BmclapiMirror, DohConfig,
    MirrorRegistry, NetClient, ProxyCredentials,
};
use crate::traits::DownloadMirror;
use crate::types::{AssetKind, NetworkSettings, ProxyKind};

#[test]
fn user_agent_is_always_polite_and_bmclapi_compliant() {
    assert!(normalize_polite_user_agent("").starts_with("DeepMinecraft/"));
    assert!(normalize_polite_user_agent("   \r\n").starts_with("DeepMinecraft/"));
    assert_eq!(
        normalize_polite_user_agent("DeepMinecraft/0.1.0"),
        "DeepMinecraft/0.1.0"
    );
    let custom = normalize_polite_user_agent("CustomBuild");
    assert!(custom.starts_with("DeepMinecraft/"));
    assert!(custom.contains("(CustomBuild)"));
}

#[test]
fn proxy_url_redaction_masks_passwords_with_at_and_multiple_urls() {
    // TV-03: password itself contains '@' and ':'!
    let tricky = "http://alice:p@ss:w@rd!@proxy.internal:8080/v1/test";
    let scrubbed = redact_url_userinfo(tricky);
    assert_eq!(
        scrubbed,
        "http://<REDACTED:proxy_auth>@proxy.internal:8080/v1/test"
    );
    assert!(!scrubbed.contains("p@ss"));
    assert!(!scrubbed.contains("w@rd"));
    assert!(!scrubbed.contains("alice"));

    // Regression A5: multiple URLs in a single message must ALL be redacted.
    let multi =
        "Forward failed (http://u1:sec@1@p1.local:8080/a) -> socks5://u2:p@ss@2@p2.local:1080/b";
    let multi_scrubbed = redact_url_userinfo(multi);
    assert_eq!(
        multi_scrubbed,
        "Forward failed (http://<REDACTED:proxy_auth>@p1.local:8080/a) -> socks5://<REDACTED:proxy_auth>@p2.local:1080/b"
    );
    assert!(!multi_scrubbed.contains("u1"));
    assert!(!multi_scrubbed.contains("sec@1"));
    assert!(!multi_scrubbed.contains("u2"));
    assert!(!multi_scrubbed.contains("p@ss@2"));
    // Idempotency check.
    assert_eq!(redact_url_userinfo(&multi_scrubbed), multi_scrubbed);

    let err = NetClient::from_proxy_url("invalid_scheme://bob:s3cr@t@127.0.0.1:1080", None)
        .expect_err("invalid scheme must fail");
    assert!(!err.message.contains("s3cr@t"));
    assert!(!err.message.contains("bob"));
    assert!(err.message.contains("<REDACTED:proxy_auth>"));

    let creds = ProxyCredentials::new("bob", "super_s3cr@t_pass");
    let debug_str = format!("{creds:?}");
    assert!(!debug_str.contains("super_s3cr@t_pass"));
    assert!(!debug_str.contains("bob"));
}

#[tokio::test]
async fn gcra_rate_limiter_throttles_single_and_concurrent_workers_and_supports_cancel() {
    // Rate = 20 KiB/s, burst = 16 KiB -> acquiring 24 KiB needs ~400ms wait.
    let limiter = Arc::new(BandwidthLimiter::new(Some(20 * 1024)));
    let cancel = CancellationToken::new();

    let start = Instant::now();
    limiter
        .acquire(24 * 1024, &cancel)
        .await
        .expect("acquire within rate limit");
    assert!(start.elapsed() >= Duration::from_millis(250));

    // Regression A1: 6 concurrent workers each acquiring 8 KiB (total 48 KiB) at 64 KiB/s
    // (burst 16 KiB -> remaining 32 KiB at 64 KiB/s MUST take ~500ms, NOT ~0ms/parallel sleep).
    let conc_limiter = Arc::new(BandwidthLimiter::new(Some(64 * 1024)));
    let conc_start = Instant::now();
    let mut handles = Vec::new();
    for _ in 0..6 {
        let lim = Arc::clone(&conc_limiter);
        let tok = cancel.clone();
        handles.push(tokio::spawn(async move {
            lim.acquire(8 * 1024, &tok).await.expect("worker acquire");
        }));
    }
    for h in handles {
        h.await.expect("join worker");
    }
    assert!(
        conc_start.elapsed() >= Duration::from_millis(420),
        "concurrent workers bypassed GCRA rate limit: {:?}",
        conc_start.elapsed()
    );

    // Cancel during wait must abort immediately.
    let cancel_soon = CancellationToken::new();
    let cancel_trigger = cancel_soon.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(20)).await;
        cancel_trigger.cancel();
    });
    let err = limiter
        .acquire(256 * 1024, &cancel_soon)
        .await
        .expect_err("must cancel");
    assert_eq!(err.code, crate::error::ErrorCode::Cancelled);
}

#[tokio::test]
async fn doh_json_resolver_wires_into_http_transport_clears_cache_and_falls_back() {
    let doh_hits = Arc::new(AtomicUsize::new(0));
    let doh_hits_srv = Arc::clone(&doh_hits);

    let doh_app = Router::new()
        .route(
            "/resolve",
            get(move || {
                let hits = Arc::clone(&doh_hits_srv);
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    Json(serde_json::json!({
                        "Status": 0,
                        "Answer": [
                            { "name": "doh-routed.invalid.", "type": 1, "TTL": 120, "data": "127.0.0.1" }
                        ]
                    }))
                }
            }),
        )
        .route("/broken-json", get(|| async { "not-valid-json-at-all" }));

    let doh_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind DoH mock");
    let doh_addr = doh_listener.local_addr().unwrap();
    let doh_srv = tokio::spawn(async move {
        let _ = axum::serve(doh_listener, doh_app).await;
    });

    let target_app = Router::new().route("/ping", get(|| async { "pong-via-doh" }));
    let target_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind target HTTP mock");
    let target_port = target_listener.local_addr().unwrap().port();
    let target_srv = tokio::spawn(async move {
        let _ = axum::serve(target_listener, target_app).await;
    });

    let settings = NetworkSettings {
        proxy_kind: ProxyKind::Direct,
        doh_enabled: true,
        doh_url: Some(format!("http://{doh_addr}/resolve")),
        ..NetworkSettings::default()
    };
    let client = NetClient::new(&settings, None).expect("build client");
    let cancel = CancellationToken::new();

    // Regression A2: `.invalid` TLD fails OS DNS, proving HTTP transport uses our DoH `Resolve`!
    let body = client
        .get_bytes(
            &format!("http://doh-routed.invalid:{target_port}/ping"),
            &cancel,
        )
        .await
        .expect("HTTP request resolved via DoH");
    assert_eq!(&body[..], b"pong-via-doh");
    assert_eq!(doh_hits.load(Ordering::SeqCst), 1);

    // Cached lookup does not hit DoH endpoint a second time.
    let ips_cached = client
        .resolve_via_doh("doh-routed.invalid", &cancel)
        .await
        .expect("cached DoH");
    assert_eq!(ips_cached, vec![Ipv4Addr::new(127, 0, 0, 1)]);
    assert_eq!(doh_hits.load(Ordering::SeqCst), 1);

    // `set_doh_config` with a broken JSON endpoint clears stale cache and falls back cleanly.
    client.set_doh_config(DohConfig {
        enabled: true,
        endpoint_url: format!("http://{doh_addr}/broken-json"),
        timeout_ms: 2_000,
        fallback_to_system_dns: true,
    });
    let fallback_ips = client
        .resolve_via_doh("doh-routed.invalid", &cancel)
        .await
        .expect("broken DoH JSON falls back when fallback_to_system_dns = true");
    assert!(fallback_ips.is_empty());

    // One-click switch back to OS system DNS disables DoH and clears cache.
    client.switch_to_system_dns().await;
    assert!(!client.doh_config().enabled);

    doh_srv.abort();
    target_srv.abort();
}

#[test]
fn bmclapi_rewrites_mojang_assets_libraries_fabric_and_neoforge_urls() {
    let mirror = BmclapiMirror::default();

    assert_eq!(
        mirror.rewrite_url(
            "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json",
            AssetKind::Manifest
        ),
        Some("https://bmclapi2.bangbang93.com/mc/game/version_manifest_v2.json".to_string())
    );
    assert_eq!(
        mirror.rewrite_url(
            "https://piston-data.mojang.com/v1/objects/abcdef/client.jar",
            AssetKind::ClientJar
        ),
        Some("https://bmclapi2.bangbang93.com/v1/objects/abcdef/client.jar".to_string())
    );
    assert_eq!(
        mirror.rewrite_url(
            "https://resources.download.minecraft.net/ab/abcdef123456",
            AssetKind::Asset
        ),
        Some("https://bmclapi2.bangbang93.com/assets/ab/abcdef123456".to_string())
    );
    assert_eq!(
        mirror.rewrite_url(
            "https://libraries.minecraft.net/com/mojang/brigadier/1.0.18/brigadier-1.0.18.jar",
            AssetKind::Library
        ),
        Some(
            "https://bmclapi2.bangbang93.com/maven/com/mojang/brigadier/1.0.18/brigadier-1.0.18.jar"
                .to_string()
        )
    );
    assert_eq!(
        mirror.rewrite_url(
            "https://meta.fabricmc.net/v2/versions/loader/1.21.1",
            AssetKind::LoaderMeta
        ),
        Some("https://bmclapi2.bangbang93.com/fabric-meta/v2/versions/loader/1.21.1".to_string())
    );
    assert_eq!(
        mirror.rewrite_url(
            "https://maven.fabricmc.net/net/fabricmc/fabric-loader/0.16.10/fabric-loader-0.16.10.jar",
            AssetKind::Library
        ),
        Some(
            "https://bmclapi2.bangbang93.com/maven/net/fabricmc/fabric-loader/0.16.10/fabric-loader-0.16.10.jar"
                .to_string()
        )
    );
    assert_eq!(
        mirror.rewrite_url(
            "https://maven.neoforged.net/releases/net/neoforged/neoforge/21.1.72/neoforge-21.1.72-installer.jar",
            AssetKind::LoaderMeta
        ),
        Some(
            "https://bmclapi2.bangbang93.com/maven/net/neoforged/neoforge/21.1.72/neoforge-21.1.72-installer.jar"
                .to_string()
        )
    );
    assert_eq!(
        mirror.rewrite_url(
            "https://cdn.modrinth.com/data/AABBCC/versions/1/mod.jar",
            AssetKind::Mod
        ),
        None
    );
}

#[test]
fn disabling_mirror_cancels_only_its_own_token_and_reenabling_refreshes_it() {
    let registry = MirrorRegistry::default();
    let bmcl_token = registry
        .mirror_cancel_token("bmclapi")
        .expect("bmclapi registered");
    let mojang_token = registry
        .mirror_cancel_token("mojang")
        .expect("mojang registered");

    assert!(!bmcl_token.is_cancelled());
    assert!(!mojang_token.is_cancelled());

    assert!(registry.set_mirror_enabled("bmclapi", false));
    assert!(bmcl_token.is_cancelled());
    assert!(!mojang_token.is_cancelled());

    let active = registry.active_snapshots();
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].mirror.id(), "mojang");

    assert!(registry.set_mirror_enabled("bmclapi", true));
    let refreshed_bmcl_token = registry
        .mirror_cancel_token("bmclapi")
        .expect("bmclapi token");
    assert!(!refreshed_bmcl_token.is_cancelled());
    assert_eq!(registry.active_snapshots().len(), 2);
}
