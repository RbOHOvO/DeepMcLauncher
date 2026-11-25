//! Unit tests for `net::client`, `net::doh`, `net::limiter`, and `net::mirrors`.

use std::net::Ipv4Addr;
use std::time::{Duration, Instant};

use axum::routing::get;
use axum::{Json, Router};
use tokio_util::sync::CancellationToken;

use crate::net::{
    normalize_polite_user_agent, redact_url_userinfo, BandwidthLimiter, BmclapiMirror,
    MirrorRegistry, NetClient, ProxyCredentials,
};
use crate::traits::DownloadMirror;
use crate::types::{AssetKind, NetworkSettings};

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
fn proxy_url_redaction_masks_passwords_containing_at_symbol() {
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
async fn token_bucket_rate_limiter_throttles_and_supports_cancel() {
    // Rate = 20 KiB/s, initial burst = 16 KiB -> acquiring 32 KiB needs ~0.8s wait.
    let limiter = BandwidthLimiter::new(Some(20 * 1024));
    let cancel = CancellationToken::new();

    let start = Instant::now();
    limiter
        .acquire(24 * 1024, &cancel)
        .await
        .expect("acquire within rate limit");
    assert!(start.elapsed() >= Duration::from_millis(250));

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
async fn doh_json_resolver_and_one_click_system_dns_switch_work() {
    let app = Router::new().route(
        "/resolve",
        get(|| async {
            Json(serde_json::json!({
                "Status": 0,
                "Answer": [
                    { "name": "piston-meta.mojang.com.", "type": 5, "TTL": 120, "data": "alias.mojang.com." },
                    { "name": "alias.mojang.com.", "type": 1, "TTL": 60, "data": "203.0.113.42" }
                ]
            }))
        }),
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind DoH mock");
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let settings = NetworkSettings {
        doh_enabled: true,
        doh_url: Some(format!("http://{addr}/resolve")),
        ..NetworkSettings::default()
    };
    let client = NetClient::new(&settings, None).expect("build client");
    let cancel = CancellationToken::new();

    let ips = client
        .resolve_via_doh("piston-meta.mojang.com", &cancel)
        .await
        .expect("resolve via DoH");
    assert_eq!(ips, vec![Ipv4Addr::new(203, 0, 113, 42)]);

    // One-click switch back to OS system DNS disables DoH and clears cache.
    client.switch_to_system_dns().await;
    assert!(!client.doh_config().enabled);
    let after_switch = client
        .resolve_via_doh("piston-meta.mojang.com", &cancel)
        .await
        .expect("system DNS passthrough");
    assert!(after_switch.is_empty());

    srv.abort();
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
