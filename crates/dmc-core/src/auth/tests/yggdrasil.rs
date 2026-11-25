//! Yggdrasil discovery, strict `204` validate, bounded JSON, 8 KiB `prefetched` cap and parallel lock tests.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use axum::extract::State;
use axum::http::{header, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{MockCredentials, MockHttp, PROFILE_UUID};
use crate::auth::yggdrasil::{parse_yggdrasil_url, YggdrasilAuthProvider, YGGDRASIL_PRESETS};
use crate::auth::{AuthCredentialStore, AuthCredentials};
use crate::error::ErrorCode;
use crate::traits::AuthProvider;
use crate::types::{AccountKind, RedactedSecret};

const METADATA: &str = r#"{"meta":{"serverName":"MockSkin"},"skinDomains":[]}"#;
const FIRST_TOKEN: &str = "mock-yggdrasil-original-token";
const ROTATED_TOKEN: &str = "mock-yggdrasil-rotated-token";
const OTHER_PROFILE_UUID: &str = "36532b5ec4423dbba24cc7e55d0f979a";
const JAR: &str = "launcher tools/authlib-injector.jar";

#[derive(Default)]
struct MockState {
    client_token: Mutex<String>,
    validates: AtomicUsize,
    refreshes: AtomicUsize,
    multiple_profiles: bool,
}

async fn mock_provider(
    state: Arc<MockState>,
) -> (MockHttp, YggdrasilAuthProvider, Arc<MockCredentials>) {
    let app = Router::new()
        .route(
            "/",
            get(|| async {
                (
                    StatusCode::TEMPORARY_REDIRECT,
                    [(header::LOCATION, "/discovery")],
                )
            }),
        )
        .route(
            "/discovery",
            get(|| async {
                (
                    [("X-Authlib-Injector-API-Location", "/base/api/yggdrasil")],
                    "not the metadata",
                )
            }),
        )
        .route("/base/api/yggdrasil", get(|| async { METADATA }))
        .route(
            "/base/api/yggdrasil/authserver/authenticate",
            post(authenticate),
        )
        .route("/base/api/yggdrasil/authserver/validate", post(validate))
        .route("/base/api/yggdrasil/authserver/refresh", post(refresh))
        .with_state(state);
    let http = MockHttp::start(app).await;
    let store = Arc::new(MockCredentials::default());
    let provider = YggdrasilAuthProvider::new(
        reqwest::Client::builder().no_proxy(),
        store.clone(),
        PathBuf::from(JAR),
    )
    .unwrap();
    (http, provider, store)
}

async fn authenticate(State(state): State<Arc<MockState>>, Json(body): Json<Value>) -> Json<Value> {
    assert_eq!(body["username"], "skin-site-login");
    assert_eq!(body["password"], "mock-password");
    assert_eq!(body["agent"], json!({ "name": "Minecraft", "version": 1 }));
    let client_token = body["clientToken"].as_str().unwrap();
    assert_eq!(Uuid::parse_str(client_token).unwrap().get_version_num(), 4);
    *state.client_token.lock().unwrap() = client_token.to_owned();
    let selected = json!({ "id": PROFILE_UUID, "name": "SkinPlayer" });
    let (selected_profile, available_profiles) = if state.multiple_profiles {
        (
            Value::Null,
            json!([selected, { "id": OTHER_PROFILE_UUID, "name": "OtherPlayer" }]),
        )
    } else {
        (selected.clone(), json!([selected]))
    };
    Json(json!({
        "accessToken": FIRST_TOKEN,
        "clientToken": client_token,
        "selectedProfile": selected_profile,
        "availableProfiles": available_profiles,
    }))
}

async fn validate(State(state): State<Arc<MockState>>, Json(body): Json<Value>) -> StatusCode {
    state.validates.fetch_add(1, Ordering::Relaxed);
    assert_eq!(body["clientToken"], *state.client_token.lock().unwrap());
    match body["accessToken"].as_str().unwrap() {
        FIRST_TOKEN => StatusCode::FORBIDDEN,
        ROTATED_TOKEN => StatusCode::NO_CONTENT,
        _ => panic!("unrecognized mock access token"),
    }
}

async fn refresh(
    State(state): State<Arc<MockState>>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    state.refreshes.fetch_add(1, Ordering::Relaxed);
    assert_eq!(body["clientToken"], *state.client_token.lock().unwrap());
    assert_eq!(body["accessToken"], FIRST_TOKEN);
    let profile = if state.multiple_profiles {
        let profile = body["selectedProfile"].clone();
        assert_eq!(profile["id"], OTHER_PROFILE_UUID);
        assert_eq!(profile["name"], "OtherPlayer");
        profile
    } else {
        assert!(body.get("selectedProfile").is_none());
        json!({ "id": PROFILE_UUID, "name": "RenamedSkinPlayer" })
    };

    Json(json!({
        "accessToken": ROTATED_TOKEN,
        "clientToken": body["clientToken"],
        "selectedProfile": profile,
    }))
}

#[test]
fn yggdrasil_shortcut_decodes_once_and_rejects_invalid_or_unsafe_urls() {
    let encoded = "authlib-injector:yggdrasil-server:https%3A%2F%2Fskin.example%2Fa+b%252F";
    assert_eq!(
        parse_yggdrasil_url(encoded).unwrap().as_str(),
        "https://skin.example/a+b%2F",
    );
    for invalid in [
        "authlib-injector:yggdrasil-server:https%ZZ",
        "authlib-injector:yggdrasil-server:https%3A%2F%2Fskin.example%2F%FF",
        "https://user:password@skin.example/",
        "http://skin.example/",
        "file:///skin",
    ] {
        assert_eq!(
            parse_yggdrasil_url(invalid).unwrap_err().code,
            ErrorCode::AuthFailed
        );
    }
    assert_eq!(
        YGGDRASIL_PRESETS[0].api_url,
        "https://littleskin.cn/api/yggdrasil"
    );
    assert!(YGGDRASIL_PRESETS
        .iter()
        .any(|preset| preset.name == "Ely.by"));
}

#[tokio::test]
async fn yggdrasil_discovers_logs_in_validates_refreshes_and_builds_jvm_args() {
    let state = Arc::new(MockState::default());
    let (http, provider, store) = mock_provider(state.clone()).await;
    let encoded: String =
        url::form_urlencoded::byte_serialize(http.base.as_str().as_bytes()).collect();
    let link = format!("authlib-injector:yggdrasil-server:{encoded}");
    let server = provider
        .discover(&link, CancellationToken::new())
        .await
        .unwrap();
    let api = http.url("base/api/yggdrasil");
    assert_eq!(server.api_url(), &api);
    assert_eq!(
        STANDARD
            .decode(server.authlib_injector_prefetched())
            .unwrap(),
        METADATA.as_bytes(),
    );

    let outcome = provider
        .login(
            &server,
            "skin-site-login",
            &RedactedSecret::new("mock-password"),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(outcome.account.kind, AccountKind::Yggdrasil);
    assert_eq!(
        outcome.account.yggdrasil_api_url.as_deref(),
        Some(api.as_str())
    );
    assert_eq!(outcome.tokens.access_token, FIRST_TOKEN);
    assert_eq!(outcome.tokens.username, "SkinPlayer");
    assert_eq!(outcome.tokens.user_type, "mojang");
    assert_eq!(outcome.tokens.uuid, PROFILE_UUID);
    assert_eq!(
        outcome.tokens.extra_jvm_args,
        [
            format!("-javaagent:{JAR}={api}"),
            format!(
                "-Dauthlibinjector.yggdrasil.prefetched={}",
                STANDARD.encode(METADATA)
            ),
        ]
    );
    let debug = format!("{outcome:?}");
    assert!(!debug.contains(FIRST_TOKEN));
    assert!(!debug.contains(&*state.client_token.lock().unwrap()));

    let key = outcome.account.cred_key.as_deref().unwrap();
    store.save(key, &outcome.credentials).await.unwrap();
    let mut different_server = outcome.account.clone();
    different_server.yggdrasil_api_url = Some(http.url("different-root").to_string());
    let error = provider
        .refresh_or_prepare_launch(&different_server, CancellationToken::new())
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::AuthFailed);
    assert_eq!(state.validates.load(Ordering::Relaxed), 0);
    for _ in 0..2 {
        let tokens = provider
            .refresh_or_prepare_launch(&outcome.account, CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(tokens.access_token, ROTATED_TOKEN);
        assert_eq!(tokens.username, "RenamedSkinPlayer");
        assert_eq!(tokens.extra_jvm_args, outcome.tokens.extra_jvm_args);
    }
    assert_eq!(state.refreshes.load(Ordering::Relaxed), 1);
    assert_eq!(state.validates.load(Ordering::Relaxed), 2);
    let Some(AuthCredentials::Yggdrasil { access_token, .. }) = store.load(key).await.unwrap()
    else {
        panic!("missing persisted credentials");
    };
    assert_eq!(access_token.expose_secret(), ROTATED_TOKEN);
}

#[tokio::test]
async fn yggdrasil_authenticates_and_binds_an_explicit_role() {
    let state = Arc::new(MockState {
        multiple_profiles: true,
        ..MockState::default()
    });
    let (http, provider, _) = mock_provider(state.clone()).await;
    let server = provider
        .discover(
            http.url("base/api/yggdrasil").as_str(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let login = provider
        .begin_login(
            &server,
            "skin-site-login",
            &RedactedSecret::new("mock-password"),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let [first, other] = login.profiles() else {
        panic!("expected two profiles");
    };
    assert_eq!(first.name, "SkinPlayer");
    assert_eq!(other.name, "OtherPlayer");
    let other_id = other.id;
    let outcome = login
        .complete(Some(other_id), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(outcome.tokens.uuid, OTHER_PROFILE_UUID);
    assert_eq!(outcome.tokens.access_token, ROTATED_TOKEN);
    assert_eq!(state.refreshes.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn yggdrasil_does_not_forward_passwords_across_http_redirects() {
    let leaked = Arc::new(AtomicUsize::new(0));
    let spy = MockHttp::start(Router::new().route(
        "/spy",
        post({
            let leaked = leaked.clone();
            move || async move {
                leaked.fetch_add(1, Ordering::Relaxed);
                StatusCode::BAD_REQUEST
            }
        }),
    ))
    .await;
    let redirect = spy.url("spy").to_string();
    let http = MockHttp::start(
        Router::new()
            .route("/api", get(|| async { METADATA }))
            .route(
                "/api/authserver/authenticate",
                post(move || async move {
                    (
                        StatusCode::TEMPORARY_REDIRECT,
                        [(header::LOCATION, redirect)],
                    )
                }),
            ),
    )
    .await;
    let provider = YggdrasilAuthProvider::new(
        reqwest::Client::builder().no_proxy(),
        Arc::new(MockCredentials::default()),
        PathBuf::from(JAR),
    )
    .unwrap();
    let server = provider
        .discover(http.url("api").as_str(), CancellationToken::new())
        .await
        .unwrap();
    let error = provider
        .login(
            &server,
            "skin-site-login",
            &RedactedSecret::new("mock-password"),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::AuthFailed);
    assert_eq!(leaked.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn yggdrasil_enforces_204_validate_bounded_json_and_8kib_prefetched_budget() {
    // 16 KiB valid JSON metadata -> Base64 > 21 KiB (> 8 KiB budget), so jvm_args omits prefetched (A21).
    let large_meta = json!({
        "meta": { "serverName": "BigMetaSkin", "padding": "x".repeat(12 * 1024) },
        "skinDomains": ["skin.example.com"]
    })
    .to_string();

    let http = MockHttp::start(
        Router::new()
            .route(
                "/bigmeta",
                get({
                    let large_meta = large_meta.clone();
                    move || async move { large_meta }
                }),
            )
            .route(
                "/bigmeta/authserver/authenticate",
                post(|| async move {
                    // > 2 MiB response body triggers bounded JSON rejection (B7).
                    let huge = format!(
                        "{{\"accessToken\":\"{}\"}}",
                        "a".repeat(2 * 1024 * 1024 + 512)
                    );
                    (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "application/json")],
                        huge,
                    )
                }),
            )
            .route(
                "/bigmeta/authserver/validate",
                // HTTP 200 OK instead of 204 NO_CONTENT MUST be rejected as protocol error (A20).
                post(|| async { (StatusCode::OK, "<html>captive portal</html>") }),
            ),
    )
    .await;

    let store = Arc::new(MockCredentials::default());
    let provider = YggdrasilAuthProvider::new(
        reqwest::Client::builder().no_proxy(),
        store.clone(),
        PathBuf::from(JAR),
    )
    .unwrap();

    let server = provider
        .discover(http.url("bigmeta").as_str(), CancellationToken::new())
        .await
        .unwrap();
    assert!(!server.authlib_injector_prefetched().is_empty());
    let args = server.jvm_args(std::path::Path::new(JAR)).unwrap();
    assert_eq!(
        args,
        vec![format!("-javaagent:{JAR}={}", http.url("bigmeta"))]
    );

    // Oversized `/authenticate` body (> 2 MiB) is rejected cleanly (B7).
    let oversized_err = provider
        .login(
            &server,
            "user",
            &RedactedSecret::new("pass"),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(oversized_err.code, ErrorCode::AuthFailed);

    // `/validate` returning 200 OK instead of 204 NO_CONTENT is rejected (A20).
    let api_url = http.url("bigmeta");
    store
        .save(
            "auth:ygg200",
            &AuthCredentials::Yggdrasil {
                api_url: api_url.clone(),
                profile_id: Uuid::parse_str(PROFILE_UUID).unwrap(),
                username: "YggUser".into(),
                access_token: RedactedSecret::new("tok_1"),
                client_token: RedactedSecret::new("cli_1"),
            },
        )
        .await
        .unwrap();
    let acc = crate::types::AccountRecord {
        id: "ygg200".into(),
        kind: AccountKind::Yggdrasil,
        username: "YggUser".into(),
        uuid: PROFILE_UUID.into(),
        ms_client_id: None,
        yggdrasil_api_url: Some(api_url.to_string()),
        cred_key: Some("  auth:ygg200  ".into()),
        skin_url: None,
        updated_at: String::new(),
    };
    let val_err = provider
        .refresh_or_prepare_launch(&acc, CancellationToken::new())
        .await
        .unwrap_err();
    assert_eq!(val_err.code, ErrorCode::AuthFailed);
}
