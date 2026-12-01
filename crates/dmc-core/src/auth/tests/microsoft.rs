//! Microsoft OAuth PKCE browser callback, device-code polling, per-account locking and XSTS tests.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::{Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Form, Json, Router};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use chrono::Utc;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;
use url::Url;
use uuid::Uuid;

use super::{MockCredentials, MockHttp, PROFILE_UUID};
use crate::auth::microsoft::{MicrosoftAuthProvider, MicrosoftBrowserLogin, MicrosoftEndpoints};
use crate::auth::{AuthCredentialStore, AuthCredentials};
use crate::error::ErrorCode;
use crate::traits::AuthProvider;
use crate::types::{AccountKind, AccountRecord, RedactedSecret};

const CLIENT_ID: &str = "local-mock-client-id";
const MC_TOKEN: &str = "mock-minecraft-access-token";
const MS_REFRESH: &str = "mock-microsoft-refresh-token";
const DEVICE_CODE: &str = "mock-private-device-code";
const AUTH_CODE: &str = "mock-authorization-code";

#[derive(Default)]
struct MockState {
    browser: Mutex<Option<BrowserParameters>>,
    polls: Mutex<Vec<Instant>>,
    grants: Mutex<Vec<String>>,
    device_errors: Vec<&'static str>,
    xsts_error: Option<u64>,
    minecraft_login_error: Option<(StatusCode, &'static str)>,
    mc_access_token: Option<String>,
    profile_missing: bool,
    profile_skins: Option<Value>,
}

#[derive(Clone)]
struct BrowserParameters {
    redirect: Url,
    challenge: String,
    state: String,
}

async fn mock_provider(
    state: Arc<MockState>,
) -> (MockHttp, MicrosoftAuthProvider, Arc<MockCredentials>) {
    let app = Router::new()
        .route("/oauth/authorize", get(authorize))
        .route("/oauth/token", post(oauth))
        .route("/oauth/devicecode", post(device_code))
        .route("/user/authenticate", post(xbox_live))
        .route("/xsts/authorize", post(xsts))
        .route("/authentication/login_with_xbox", post(minecraft))
        .route("/minecraft/profile", get(profile))
        .with_state(state);

    let http = MockHttp::start(app).await;
    let endpoints = MicrosoftEndpoints {
        authorize: http.url("oauth/authorize"),
        device_code: http.url("oauth/devicecode"),
        token: http.url("oauth/token"),
        xbox_live: http.url("user/authenticate"),
        xsts: http.url("xsts/authorize"),
        minecraft_login: http.url("authentication/login_with_xbox"),
        minecraft_profile: http.url("minecraft/profile"),
    };
    let store = Arc::new(MockCredentials::default());
    let provider = MicrosoftAuthProvider::new(
        Some(CLIENT_ID),
        endpoints,
        reqwest::Client::builder().no_proxy(),
        store.clone(),
    )
    .unwrap();
    (http, provider, store)
}

async fn authorize(
    State(state): State<Arc<MockState>>,
    Query(query): Query<HashMap<String, String>>,
) -> impl IntoResponse {
    let parameters = state.browser.lock().unwrap().clone().unwrap();
    assert_eq!(query["client_id"], CLIENT_ID);
    assert_eq!(query["state"], parameters.state);
    assert_eq!(query["code_challenge"], parameters.challenge);
    assert_eq!(query["code_challenge_method"], "S256");
    assert_eq!(query["redirect_uri"], parameters.redirect.as_str());
    let mut redirect = parameters.redirect;
    redirect
        .query_pairs_mut()
        .extend_pairs([("code", AUTH_CODE), ("state", &parameters.state)]);
    (
        StatusCode::FOUND,
        [(header::LOCATION, redirect.to_string())],
    )
}

async fn device_code(Form(body): Form<HashMap<String, String>>) -> Json<Value> {
    assert_eq!(body["client_id"], CLIENT_ID);
    assert_eq!(body["scope"], "XboxLive.signin offline_access");
    Json(json!({
        "device_code": DEVICE_CODE,
        "user_code": "ABCDEFGH",
        "verification_uri": "https://www.microsoft.com/link",
        "expires_in": 30,
        "interval": 1,
    }))
}

async fn oauth(
    State(state): State<Arc<MockState>>,
    Form(body): Form<HashMap<String, String>>,
) -> impl IntoResponse {
    assert_eq!(body["client_id"], CLIENT_ID);
    let grant = &body["grant_type"];
    state.grants.lock().unwrap().push(grant.clone());
    match grant.as_str() {
        "authorization_code" => {
            let browser = state.browser.lock().unwrap().clone().unwrap();
            assert_eq!(body["code"], AUTH_CODE);
            assert_eq!(body["redirect_uri"], browser.redirect.as_str());
            let verifier = &body["code_verifier"];
            assert_eq!(URL_SAFE_NO_PAD.decode(verifier).unwrap().len(), 32);
            assert_ne!(verifier, &browser.state);
            assert_eq!(
                URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes())),
                browser.challenge,
            );
        }
        "urn:ietf:params:oauth:grant-type:device_code" => {
            assert_eq!(body["device_code"], DEVICE_CODE);
            let mut polls = state.polls.lock().unwrap();
            polls.push(Instant::now());
            if let Some(error) = state.device_errors.get(polls.len() - 1) {
                return (StatusCode::BAD_REQUEST, Json(json!({ "error": error })));
            }
        }
        "refresh_token" => {
            assert_eq!(body["refresh_token"], "mock-expired-refresh");
            assert_eq!(body["scope"], "XboxLive.signin offline_access");
        }
        unknown => panic!("unexpected grant {unknown}"),
    }
    (
        StatusCode::OK,
        Json(json!({
            "access_token": "mock-oauth-access",
            "refresh_token": MS_REFRESH,
        })),
    )
}

async fn xbox_live(headers: HeaderMap, Json(body): Json<Value>) -> Json<Value> {
    assert_eq!(headers["x-xbl-contract-version"], "1");
    assert_eq!(body["Properties"]["AuthMethod"], "RPS");
    assert_eq!(body["Properties"]["RpsTicket"], "d=mock-oauth-access");
    assert_eq!(body["RelyingParty"], "http://auth.xboxlive.com");
    Json(json!({ "Token": "mock-xbl-token" }))
}

async fn xsts(State(state): State<Arc<MockState>>, Json(body): Json<Value>) -> impl IntoResponse {
    assert_eq!(body["Properties"]["UserTokens"], json!(["mock-xbl-token"]));
    assert_eq!(body["Properties"]["SandboxId"], "RETAIL");
    assert_eq!(body["RelyingParty"], "rp://api.minecraftservices.com/");
    if let Some(xerr) = state.xsts_error {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "XErr": xerr, "Message": "untrusted-mock-response" })),
        );
    }
    (
        StatusCode::OK,
        Json(json!({ "Token": "mock-xsts-token", "DisplayClaims": { "xui": [{ "uhs": "42" }] } })),
    )
}

async fn minecraft(
    State(state): State<Arc<MockState>>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    assert_eq!(body["identityToken"], "XBL3.0 x=42;mock-xsts-token");
    if let Some((status, msg)) = state.minecraft_login_error {
        return (status, msg).into_response();
    }
    let token = state.mc_access_token.as_deref().unwrap_or(MC_TOKEN);
    (
        StatusCode::OK,
        Json(json!({ "access_token": token, "expires_in": 3600 })),
    )
        .into_response()
}

async fn profile(State(state): State<Arc<MockState>>, headers: HeaderMap) -> impl IntoResponse {
    let expected = state.mc_access_token.as_deref().unwrap_or(MC_TOKEN);
    assert_eq!(headers[header::AUTHORIZATION], format!("Bearer {expected}"));
    if state.profile_missing {
        return (StatusCode::NOT_FOUND, Json(json!({})));
    }
    let mut body = json!({ "id": PROFILE_UUID, "name": "MockPlayer" });
    if let Some(skins) = &state.profile_skins {
        body["skins"] = skins.clone();
    }
    (StatusCode::OK, Json(body))
}

fn browser_parameters(session: &MicrosoftBrowserLogin, http: &MockHttp) -> BrowserParameters {
    let authorize = session.authorization_url();
    assert_eq!(authorize.path(), http.url("oauth/authorize").path());
    assert_eq!(authorize.port(), http.base.port());
    let query: HashMap<_, _> = authorize.query_pairs().collect();
    assert_eq!(query["client_id"], CLIENT_ID);
    assert_eq!(query["response_type"], "code");
    assert_eq!(query["code_challenge_method"], "S256");
    assert_eq!(query["scope"], "XboxLive.signin offline_access");
    assert_eq!(query["prompt"], "select_account");
    assert!(!query.contains_key("code_verifier"));

    let redirect = Url::parse(&query["redirect_uri"]).unwrap();
    assert_eq!(redirect.host_str(), Some("127.0.0.1"));
    assert_ne!(redirect.port().unwrap(), 0);
    assert_eq!(URL_SAFE_NO_PAD.decode(&*query["state"]).unwrap().len(), 32);
    assert_eq!(
        URL_SAFE_NO_PAD
            .decode(&*query["code_challenge"])
            .unwrap()
            .len(),
        32
    );
    BrowserParameters {
        redirect,
        challenge: query["code_challenge"].to_string(),
        state: query["state"].to_string(),
    }
}

async fn browser_callback_full(url: Url, params: &[(&str, &str)]) -> (StatusCode, String, String) {
    let response = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .get(url)
        .query(params)
        .send()
        .await
        .unwrap();
    let status = response.status();
    let content_type = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let body = response.text().await.unwrap();
    (status, content_type, body)
}

async fn browser_callback(url: Url, params: &[(&str, &str)]) -> StatusCode {
    browser_callback_full(url, params).await.0
}

#[tokio::test]
async fn browser_authorization_code_uses_pkce_and_runs_the_full_chain() {
    let state = Arc::new(MockState::default());
    let (http, provider, _) = mock_provider(state.clone()).await;
    let browser = provider.begin_browser_login().await.unwrap();
    let parameters = browser_parameters(&browser, &http);
    let second = provider.begin_browser_login().await.unwrap();
    let second_parameters = browser_parameters(&second, &http);
    assert_ne!(parameters.state, second_parameters.state);
    assert_ne!(parameters.challenge, second_parameters.challenge);
    drop(second);
    *state.browser.lock().unwrap() = Some(parameters);
    let authorize_url = browser.authorization_url().clone();
    let (outcome, response) = tokio::join!(
        browser.complete(CancellationToken::new()),
        browser_callback(authorize_url, &[]),
    );
    assert_eq!(response, StatusCode::OK);
    let outcome = outcome.unwrap();
    assert_eq!(outcome.account.kind, AccountKind::Microsoft);
    assert_eq!(outcome.account.ms_client_id.as_deref(), Some(CLIENT_ID));
    assert_eq!(outcome.account.uuid, PROFILE_UUID);
    assert_eq!(outcome.tokens.username, "MockPlayer");
    assert_eq!(outcome.tokens.user_type, "msa");
    assert_eq!(outcome.tokens.access_token, MC_TOKEN);
    assert_eq!(outcome.refresh_token.expose_secret(), MS_REFRESH);
    assert!(outcome.expires_at > Utc::now().timestamp());
    assert_eq!(*state.grants.lock().unwrap(), ["authorization_code"]);

    let debug = format!("{outcome:?} {:?}", outcome.credentials());
    assert!(!debug.contains(MC_TOKEN));
    assert!(!debug.contains(MS_REFRESH));
}

#[tokio::test]
async fn browser_rejects_missing_wrong_or_duplicate_state_and_keeps_listening() {
    let state = Arc::new(MockState::default());
    let (http, provider, _) = mock_provider(state.clone()).await;

    // 1. Stray `/` hits with missing, wrong, or duplicate `state` reply 400 and do NOT kill the session (A22),
    //    so a subsequent valid state-matched callback still completes login cleanly!
    let browser = provider.begin_browser_login().await.unwrap();
    let parameters = browser_parameters(&browser, &http);
    *state.browser.lock().unwrap() = Some(parameters.clone());
    let authorize_url = browser.authorization_url().clone();

    let complete_task = tokio::spawn(browser.complete(CancellationToken::new()));

    for bad_query in [
        vec![("code", AUTH_CODE)],
        vec![("code", AUTH_CODE), ("state", "mismatched")],
        vec![
            ("code", AUTH_CODE),
            ("state", parameters.state.as_str()),
            ("state", parameters.state.as_str()),
        ],
    ] {
        let status = browser_callback(parameters.redirect.clone(), &bad_query).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
    assert!(
        state.grants.lock().unwrap().is_empty(),
        "unmatched state must never trigger OAuth exchange"
    );

    let ok_status = browser_callback(authorize_url, &[]).await;
    assert_eq!(ok_status, StatusCode::OK);
    let outcome = complete_task.await.unwrap().unwrap();
    assert_eq!(outcome.tokens.access_token, MC_TOKEN);

    // 2. A state-matched explicit denial (`error=access_denied`) ends the session immediately with AuthFailed.
    let denied_session = provider.begin_browser_login().await.unwrap();
    let denied_params = browser_parameters(&denied_session, &http);
    let denied_query = [
        ("state", denied_params.state.as_str()),
        ("error", "access_denied"),
    ];
    let (denied_outcome, denied_status) = tokio::join!(
        denied_session.complete(CancellationToken::new()),
        browser_callback(denied_params.redirect, &denied_query),
    );
    assert_eq!(denied_status, StatusCode::BAD_REQUEST);
    assert_eq!(denied_outcome.unwrap_err().code, ErrorCode::AuthFailed);
}

#[tokio::test]
async fn device_code_waits_for_pending_and_increases_interval_on_slow_down() {
    let state = Arc::new(MockState {
        device_errors: vec!["authorization_pending", "slow_down"],
        ..MockState::default()
    });
    let (_http, provider, _) = mock_provider(state.clone()).await;
    let device = provider
        .begin_device_login(CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(device.code().user_code, "ABCDEFGH");
    assert_eq!(
        device.code().verification_uri.as_str(),
        "https://www.microsoft.com/link"
    );
    assert_eq!(device.code().expires_in, 30);
    assert_eq!(device.code().interval, 1);
    let started = Instant::now();
    let outcome = device.complete(CancellationToken::new()).await.unwrap();
    assert_eq!(outcome.account.ms_client_id.as_deref(), Some(CLIENT_ID));
    assert_eq!(outcome.tokens.access_token, MC_TOKEN);

    let polls = state.polls.lock().unwrap();
    assert_eq!(polls.len(), 3);
    assert!(polls[0].duration_since(started) >= Duration::from_secs(1));
    assert!(polls[1].duration_since(polls[0]) >= Duration::from_secs(1));
    assert!(polls[2].duration_since(polls[1]) >= Duration::from_secs(6));
}

#[tokio::test]
async fn device_code_can_be_cancelled_while_waiting_to_poll() {
    let state = Arc::new(MockState::default());
    let (_http, provider, _) = mock_provider(state.clone()).await;
    let token = CancellationToken::new();
    let device = provider.begin_device_login(token.clone()).await.unwrap();
    let (outcome, ()) = tokio::join!(device.complete(token.clone()), async {
        tokio::task::yield_now().await;
        token.cancel();
    });
    assert_eq!(outcome.unwrap_err().code, ErrorCode::Cancelled);
    assert!(state.polls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn device_code_stops_after_server_reports_expiry() {
    let state = Arc::new(MockState {
        device_errors: vec!["expired_token"],
        ..MockState::default()
    });
    let (_http, provider, _) = mock_provider(state.clone()).await;
    let error = provider
        .begin_device_login(CancellationToken::new())
        .await
        .unwrap()
        .complete(CancellationToken::new())
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::AuthFailed);
    assert!(error.message.contains("设备码已过期"));
    assert_eq!(state.polls.lock().unwrap().len(), 1);
}

fn stored_account() -> AccountRecord {
    AccountRecord {
        id: "microsoft-account-id".to_owned(),
        kind: AccountKind::Microsoft,
        username: "OldPlayerName".to_owned(),
        uuid: PROFILE_UUID.to_owned(),
        ms_client_id: None,
        yggdrasil_api_url: None,
        cred_key: Some("test:microsoft-account".to_owned()),
        skin_url: None,
        updated_at: String::new(),
    }
}

#[tokio::test]
async fn microsoft_refreshes_once_for_concurrent_launches_and_saves_rotation() {
    let state = Arc::new(MockState::default());
    let (_http, provider, store) = mock_provider(state.clone()).await;
    let account = stored_account();
    let key = account.cred_key.as_deref().unwrap();
    store
        .save(
            key,
            &AuthCredentials::Microsoft {
                profile_id: Uuid::parse_str(PROFILE_UUID).unwrap(),
                username: account.username.clone(),
                access_token: RedactedSecret::new("mock-expired-access"),
                refresh_token: RedactedSecret::new("mock-expired-refresh"),
                expires_at: Utc::now().timestamp() - 60,
            },
        )
        .await
        .unwrap();
    let (first, second) = tokio::join!(
        provider.refresh_or_prepare_launch(&account, CancellationToken::new()),
        provider.refresh_or_prepare_launch(&account, CancellationToken::new()),
    );
    for tokens in [first.unwrap(), second.unwrap()] {
        assert_eq!(tokens.access_token, MC_TOKEN);
        assert_eq!(tokens.username, "MockPlayer");
    }
    let Some(AuthCredentials::Microsoft { refresh_token, .. }) = store.load(key).await.unwrap()
    else {
        panic!("missing persisted token");
    };
    assert_eq!(refresh_token.expose_secret(), MS_REFRESH);
    assert_eq!(*state.grants.lock().unwrap(), ["refresh_token"]);
}

#[tokio::test]
async fn microsoft_maps_xsts_errors_to_safe_chinese_messages() {
    for (code, fragment) in [
        (2148916227, "已被 Xbox Live 封禁"),
        (2148916233, "尚未创建 Xbox 档案"),
        (2148916238, "加入微软家庭组"),
        (2148916235, "地区不支持 Xbox 服务"),
    ] {
        let state = Arc::new(MockState {
            xsts_error: Some(code),
            ..MockState::default()
        });
        let (_http, provider, _) = mock_provider(state).await;
        let error = provider
            .refresh(
                &stored_account(),
                &RedactedSecret::new("mock-expired-refresh"),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::AuthFailed);
        assert!(error.message.contains(fragment));
        assert!(!error.message.contains("untrusted-mock-response"));
    }
}

#[tokio::test]
async fn microsoft_explains_missing_java_ownership_or_profile() {
    let state = Arc::new(MockState {
        profile_missing: true,
        ..MockState::default()
    });
    let (_http, provider, _) = mock_provider(state).await;
    let error = provider
        .refresh(
            &stored_account(),
            &RedactedSecret::new("mock-expired-refresh"),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::AuthFailed);
    assert!(error.message.contains("未购买 Minecraft Java 版"));
}

#[tokio::test]
async fn padded_cred_key_resolves_canonical_store_entry_and_distinct_accounts_do_not_block() {
    let slow_entered = Arc::new(tokio::sync::Notify::new());
    let release_slow = Arc::new(tokio::sync::Notify::new());
    let slow_entered_route = Arc::clone(&slow_entered);
    let release_slow_route = Arc::clone(&release_slow);

    let router = Router::new().route(
        "/oauth/token",
        post(move || {
            let slow_entered = Arc::clone(&slow_entered_route);
            let release_slow = Arc::clone(&release_slow_route);
            async move {
                slow_entered.notify_one();
                release_slow.notified().await;
                (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": "invalid_grant" })),
                )
            }
        }),
    );
    let http = MockHttp::start(router).await;
    let endpoints = MicrosoftEndpoints {
        authorize: http.url("oauth/authorize"),
        device_code: http.url("oauth/devicecode"),
        token: http.url("oauth/token"),
        xbox_live: http.url("user/authenticate"),
        xsts: http.url("xsts/authorize"),
        minecraft_login: http.url("authentication/login_with_xbox"),
        minecraft_profile: http.url("minecraft/profile"),
    };
    let store = Arc::new(MockCredentials::default());
    let provider = MicrosoftAuthProvider::with_client_factory(
        Some(CLIENT_ID),
        endpoints,
        Arc::new(|| Ok(reqwest::Client::builder().no_proxy())),
        store.clone(),
    )
    .unwrap();
    provider.reload_http_client().unwrap();

    // Account 1 is expired and will stall on `/oauth/token`.
    let acc_slow = stored_account();
    store
        .save(
            acc_slow.cred_key.as_deref().unwrap(),
            &AuthCredentials::Microsoft {
                profile_id: Uuid::parse_str(PROFILE_UUID).unwrap(),
                username: "SlowUser".into(),
                access_token: RedactedSecret::new("expired"),
                refresh_token: RedactedSecret::new("refresh_slow"),
                expires_at: Utc::now().timestamp() - 120,
            },
        )
        .await
        .unwrap();

    // Account 2 has a valid cached token AND a whitespace-padded `cred_key` in AccountRecord (A18, B3).
    let uuid_fast = Uuid::new_v4();
    let mut acc_fast = stored_account();
    acc_fast.id = "ms-fast-id".into();
    acc_fast.uuid = uuid_fast.simple().to_string();
    acc_fast.cred_key = Some("  test:ms-fast  ".into());
    store
        .save(
            "test:ms-fast",
            &AuthCredentials::Microsoft {
                profile_id: uuid_fast,
                username: "FastUser".into(),
                access_token: RedactedSecret::new("cached-fast-token"),
                refresh_token: RedactedSecret::new("refresh_fast"),
                expires_at: Utc::now().timestamp() + 3600,
            },
        )
        .await
        .unwrap();

    let slow_provider = provider.clone();
    let slow_handle = tokio::spawn(async move {
        slow_provider
            .refresh_or_prepare_launch(&acc_slow, CancellationToken::new())
            .await
    });

    slow_entered.notified().await;

    // Account 2 MUST complete immediately without waiting on Account 1's per-account lock!
    let fast_tokens = tokio::time::timeout(
        Duration::from_secs(2),
        provider.refresh_or_prepare_launch(&acc_fast, CancellationToken::new()),
    )
    .await
    .expect("second Microsoft account must not be blocked by first account's refresh lock")
    .unwrap();
    assert_eq!(fast_tokens.access_token, "cached-fast-token");
    assert_eq!(fast_tokens.username, "FastUser");

    release_slow.notify_one();
    assert_eq!(
        slow_handle.await.unwrap().unwrap_err().code,
        ErrorCode::AuthFailed
    );
}

#[tokio::test]
async fn microsoft_profile_extracts_active_skin_and_upgrades_textures_to_https() {
    let state = Arc::new(MockState {
        profile_skins: Some(json!([
            {
                "id": "inactive-skin",
                "state": "INACTIVE",
                "url": "http://textures.minecraft.net/texture/oldskin"
            },
            {
                "id": "active-skin",
                "state": "ACTIVE",
                "url": "http://textures.minecraft.net/texture/activeskin123"
            }
        ])),
        ..MockState::default()
    });
    let (http, provider, _) = mock_provider(state.clone()).await;
    let browser = provider.begin_browser_login().await.unwrap();
    let parameters = browser_parameters(&browser, &http);
    *state.browser.lock().unwrap() = Some(parameters.clone());
    let auth_url = browser.authorization_url().clone();
    let cancel = CancellationToken::new();
    let login = tokio::spawn(async move { browser.complete(cancel).await });
    let status = browser_callback(
        auth_url,
        &[
            ("client_id", CLIENT_ID),
            ("state", &parameters.state),
            ("code_challenge", &parameters.challenge),
            ("code_challenge_method", "S256"),
            ("redirect_uri", parameters.redirect.as_str()),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let outcome = login.await.unwrap().unwrap();
    assert_eq!(
        outcome.account.skin_url.as_deref(),
        Some("https://textures.minecraft.net/texture/activeskin123")
    );
}

#[tokio::test]
async fn browser_login_uses_select_account_and_returns_styled_html_callback() {
    let state = Arc::new(MockState::default());
    let (http, provider, _) = mock_provider(state.clone()).await;
    let browser = provider.begin_browser_login().await.unwrap();
    let parameters = browser_parameters(&browser, &http);
    let query: HashMap<_, _> = browser.authorization_url().query_pairs().collect();
    assert_eq!(query["prompt"], "select_account");
    *state.browser.lock().unwrap() = Some(parameters);
    let authorize_url = browser.authorization_url().clone();
    let (outcome, (status, content_type, body)) = tokio::join!(
        browser.complete(CancellationToken::new()),
        browser_callback_full(authorize_url, &[]),
    );
    assert_eq!(status, StatusCode::OK);
    assert!(content_type.contains("text/html"));
    assert!(body.contains("DeepMinecraft"));
    assert!(outcome.is_ok());
}

#[tokio::test]
async fn microsoft_maps_http_403_invalid_app_registration_to_whitelist_guidance() {
    let state = Arc::new(MockState {
        minecraft_login_error: Some((
            StatusCode::FORBIDDEN,
            "Invalid app registration, see https://aka.ms/AppRegInfo",
        )),
        ..MockState::default()
    });
    let (_http, provider, _) = mock_provider(state).await;
    let error = provider
        .refresh(
            &stored_account(),
            &RedactedSecret::new("mock-expired-refresh"),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::AuthFailed);
    assert!(error.message.contains("白名单审核"));
    assert!(error
        .hint
        .as_deref()
        .is_some_and(|hint| hint.contains("aka.ms/mce-reviewappid")));
}

#[tokio::test]
async fn microsoft_extracts_jwt_xuid_and_populates_client_id_in_launch_tokens() {
    let header_b64 = URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256","typ":"JWT"}"#);
    let payload_b64 = URL_SAFE_NO_PAD.encode(r#"{"xuid":"2533274839000001","ygt":"mock"}"#);
    let jwt = format!("{header_b64}.{payload_b64}.mock-signature");
    let state = Arc::new(MockState {
        mc_access_token: Some(jwt.clone()),
        ..MockState::default()
    });
    let (_http, provider, _) = mock_provider(state).await;
    let outcome = provider
        .refresh(
            &stored_account(),
            &RedactedSecret::new("mock-expired-refresh"),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(outcome.tokens.access_token, jwt);
    assert_eq!(outcome.tokens.xuid.as_deref(), Some("2533274839000001"));
    assert_eq!(outcome.tokens.client_id.as_deref(), Some(CLIENT_ID));
}
