//! 本机 HTTP 环境验证模型客户端的 DoH 与禁止重定向行为。

use dmc_core::security::Redactor;
use dmc_core::{ErrorCode, EventBus};
use serde_json::json;
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn llm_client_from_net_client_uses_configured_doh_and_refuses_redirects() {
    use axum::routing::{get, post};
    use axum::{Json, Router};
    use dmc_ai::llm::{ChatTurn, LlmClient};
    use dmc_core::net::NetClient;
    use dmc_core::{NetworkSettings, ProxyKind, ReasoningReplayPolicy, RedactedSecret};

    let doh_app = Router::new().route(
        "/resolve",
        get(|| async {
            Json(json!({
                "Status": 0,
                "Answer": [{"name": "llm-test.invalid.", "type": 1, "TTL": 60, "data": "127.0.0.1"}]
            }))
        }),
    );
    let doh_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let doh_addr = doh_listener.local_addr().unwrap();
    let doh_srv = tokio::spawn(async move {
        let _ = axum::serve(doh_listener, doh_app).await;
    });

    let redirect_app = Router::new().route(
        "/v1/chat/completions",
        post(|| async { axum::response::Redirect::temporary("http://127.0.0.1:9/steal") }),
    );
    let llm_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let llm_port = llm_listener.local_addr().unwrap().port();
    let llm_srv = tokio::spawn(async move {
        let _ = axum::serve(llm_listener, redirect_app).await;
    });

    let net = NetClient::new(
        &NetworkSettings {
            proxy_kind: ProxyKind::Direct,
            doh_enabled: true,
            doh_url: Some(format!("http://{doh_addr}/resolve")),
            ..NetworkSettings::default()
        },
        None,
    )
    .unwrap();
    let redactor = Redactor::with_home("");
    let client = LlmClient::from_net_client(&net, redactor.clone(), EventBus::default()).unwrap();
    let prof = dmc_core::AiProfileMeta {
        id: "test-profile".into(),
        name: "Test".into(),
        base_url: format!("http://llm-test.invalid:{llm_port}/v1"),
        model_id: "test".into(),
        role: "primary".into(),
        context_window: 65536,
        cred_key: String::new(),
        reasoning_replay_policy: ReasoningReplayPolicy::Omit,
        is_active: true,
    };
    let prompt = dmc_ai::prompt::Prompt::new(
        dmc_ai::tools::FrozenTools::build_default(),
        &dmc_ai::prompt::HostSummary {
            os: "test".into(),
            chip: "test".into(),
            memory_mib: 0,
        },
        None,
        None,
        &redactor,
    )
    .unwrap();
    let history = [dmc_ai::diary::DiaryEvent::UserInput {
        turn_id: "t1".into(),
        text: "hi".into(),
        attached_run_id: None,
        mode: None,
        images: Vec::new(),
        created_at: 0,
    }];
    let turn = ChatTurn {
        session_id: "s1",
        turn_id: "t1",
        diary_events: &history,
        goal_progress: None,
    };
    let key = RedactedSecret::new("sk-secret-bearer");
    let err = client
        .stream_chat(&prof, Some(&key), &prompt, &turn, &CancellationToken::new())
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::NetworkError);
    assert!(err.message.contains("307"));

    doh_srv.abort();
    llm_srv.abort();
}
