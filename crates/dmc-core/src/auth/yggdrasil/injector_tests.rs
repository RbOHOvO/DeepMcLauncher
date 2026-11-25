//! 外置登录跨源确认与预取元数据展示边界回归测试。

use std::path::PathBuf;
use std::sync::Arc;

use tokio_util::sync::CancellationToken;

use super::*;
use crate::auth::tests::MockCredentials;
use crate::{ErrorCode, RedactedSecret};

#[tokio::test]
async fn yggdrasil_cross_origin_login_requires_confirmation_before_password_post() {
    let original = Url::parse("https://skins.example.org/front").unwrap();
    let target = Url::parse("https://accounts.example.org/api").unwrap();
    let server = parse_metadata(original.origin(), target.clone(), b"{}").unwrap();
    let provider = YggdrasilAuthProvider::new(
        reqwest::Client::builder().no_proxy(),
        Arc::new(MockCredentials::default()),
        PathBuf::from("authlib-injector.jar"),
    )
    .unwrap();
    let error = provider
        .begin_login(
            &server,
            "test-user",
            &RedactedSecret::new("test-password"),
            CancellationToken::new(),
        )
        .await
        .err()
        .unwrap();
    assert_eq!(error.code, ErrorCode::AuthFailed);
    assert_eq!(
        error.hint.as_deref(),
        Some("resolved_origin=https://accounts.example.org")
    );
    assert!(server
        .require_confirmed_origin(Some("https://skins.example.org"))
        .is_err());
    server
        .require_confirmed_origin(Some("https://accounts.example.org"))
        .unwrap();
    parse_metadata(target.origin(), target, b"{}")
        .unwrap()
        .require_confirmed_origin(None)
        .unwrap();
}

#[test]
fn yggdrasil_display_metadata_exposes_only_whitelisted_fields() {
    let target = Url::parse("https://accounts.example.org/api").unwrap();
    let server = parse_metadata(
        target.origin(),
        target,
        br#"{"meta":{"serverName":"Skin Server","implementationName":"Test","private":"opaque-secret"},
             "skinDomains":[".skins.example.org", "https://other.example.net"], "signaturePublickey":"opaque-key"}"#,
    )
    .unwrap();
    let json = serde_json::to_value(server.display_metadata()).unwrap();
    assert_eq!(
        json,
        serde_json::json!({
            "server_name": "Skin Server",
            "implementation_name": "Test",
            "skin_domains": [".skins.example.org"],
        })
    );
    assert!(!server.authlib_injector_prefetched().is_empty());
}
