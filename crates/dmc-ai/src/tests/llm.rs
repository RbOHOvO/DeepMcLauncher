//! 离线验证 SSE 字节切分、用量、取消与实时事件脱敏。

use dmc_core::security::Redactor;
use dmc_core::{ErrorCode, EventBus, TOPIC_AI_STREAM_DELTA};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use crate::llm::{ChatTurn, SafeDeltas};
use crate::llm_sse::{SseParser, StreamDelta};

fn sse(frame: Value) -> String {
    format!("data: {frame}\r\n\r\n")
}

#[test]
fn sse_joins_utf8_reasoning_think_tags_and_interleaved_tool_calls() {
    let frames = [
        sse(json!({"choices":[{"index":0,"delta":{
            "reasoning_content":"显", "content":"前缀<th",
            "tool_calls":[
                {"index":1,"id":"call_","function":{"name":"artifact__","arguments":"{\"artifact_id\":"}},
                {"index":0,"id":"call_","function":{"name":"instance__","arguments":"{"}}
            ]
        }}]})),
        sse(json!({"choices":[{"index":0,"delta":{
            "reasoning_content":"式", "content":"ink> 标签思考</thi",
            "tool_calls":[
                {"index":0,"id":"zero","function":{"name":"list","arguments":"}"}},
                {"index":1,"id":"one","function":{"name":"read","arguments":"\"产物\"}"}}
            ]
        }}]})),
        sse(json!({"choices":[{"index":0,"delta":{"content":"nk>正文"},"finish_reason":"tool_calls"}]})),
        sse(json!({"choices":[],"usage":{
            "prompt_tokens":80, "completion_tokens":20, "total_tokens":100,
            "prompt_cache_hit_tokens":70, "prompt_tokens_details":{"cached_tokens":65}
        }})),
        "data: [DONE]\r\n\r\n".to_owned(),
    ].concat();
    let mut parser = SseParser::new(CancellationToken::new());
    let mut changes = Vec::new();
    for fragment in frames.as_bytes().chunks(1) {
        changes.extend(parser.feed(fragment).unwrap());
    }
    assert!(parser.is_done());
    let (response, tail) = parser.finish().unwrap();
    changes.extend(tail);
    assert!(changes.contains(&StreamDelta::Reasoning("显".into())));
    assert!(changes.contains(&StreamDelta::Text("正文".into())));
    assert_eq!(response.text, "前缀正文");
    assert_eq!(response.reasoning_content, "显式 标签思考");
    assert_eq!(response.tool_calls.len(), 2);
    assert_eq!(response.tool_calls[0].id, "call_zero");
    assert_eq!(response.tool_calls[0].name, "instance__list");
    assert_eq!(response.tool_calls[0].arguments, json!({}));
    assert_eq!(response.tool_calls[1].index, 1);
    assert_eq!(response.tool_calls[1].name, "artifact__read");
    assert_eq!(
        response.tool_calls[1].arguments,
        json!({"artifact_id":"产物"})
    );
    let usage = response.usage.unwrap();
    assert_eq!(
        (
            usage.prompt_tokens,
            usage.completion_tokens,
            usage.total_tokens
        ),
        (80, 20, 100)
    );
    assert_eq!(usage.prompt_cache_hit_tokens, Some(70));
    assert_eq!(usage.cached_tokens, Some(65));
}

#[test]
fn sse_handles_multiline_events_optional_vendor_usage_and_cancellation() {
    for (usage, expected) in [
        (json!({"prompt_cache_hit_tokens":42}), (Some(42), None)),
        (
            json!({"prompt_tokens_details":{"cached_tokens":24}}),
            (None, Some(24)),
        ),
    ] {
        let mut parser = SseParser::new(CancellationToken::new());
        parser.feed(b": ping\ndata: {\"choices\":[\ndata: {\"delta\":{\"content\":\"abc\"},\"finish_reason\":\"stop\"}]}\n\n").unwrap();
        parser.feed(sse(json!({"usage":usage})).as_bytes()).unwrap();
        let (response, _) = parser.finish().unwrap();
        let usage = response.usage.unwrap();
        assert_eq!(
            (usage.prompt_cache_hit_tokens, usage.cached_tokens),
            expected
        );
        assert_eq!(response.text, "abc");
    }
    let token = CancellationToken::new();
    let mut parser = SseParser::new(token.clone());
    parser.feed(b"data: {\"choices\":").unwrap();
    token.cancel();
    assert_eq!(
        parser.feed(b"[] }\n").unwrap_err().code,
        ErrorCode::Cancelled
    );
    assert_eq!(parser.finish().unwrap_err().code, ErrorCode::Cancelled);
}

#[test]
fn sse_rejects_disconnected_or_incomplete_tool_batches() {
    let frame = sse(json!({"choices":[{"delta":{
        "tool_calls":[{"index":0,"id":"test","function":{"name":"instance__list","arguments":"{"}}]
    }}]}));
    let mut parser = SseParser::new(CancellationToken::new());
    parser.feed(frame.as_bytes()).unwrap();
    assert_eq!(parser.finish().unwrap_err().code, ErrorCode::NetworkError);
    let mut parser = SseParser::new(CancellationToken::new());
    parser.feed(frame.as_bytes()).unwrap();
    parser.feed(b"data: [DONE]\n").unwrap();
    assert_eq!(parser.finish().unwrap_err().code, ErrorCode::NetworkError);
}

#[tokio::test]
async fn event_bus_releases_safe_lines_and_masks_secrets_across_deltas() {
    let redactor = Redactor::with_home("");
    redactor.register("test", "fragmented-credential");
    let bus = EventBus::default();
    let mut receiver = bus.subscribe();
    let turn = ChatTurn {
        session_id: "session-one",
        turn_id: "turn-one",
        diary_events: &[],
        goal_progress: None,
    };
    let mut stream = SafeDeltas::new(&redactor, &bus, &turn);
    stream.push(vec![
        StreamDelta::Text("token fragment".into()),
        StreamDelta::Text("ed-credential\n余下内容在正常结束时刷新，不泄露任何部分".into()),
        StreamDelta::Reasoning("Bearer ".into()),
        StreamDelta::Reasoning("tok_half".into()),
    ]);
    let first = tokio::time::timeout(std::time::Duration::from_secs(2), receiver.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first.topic, TOPIC_AI_STREAM_DELTA);
    assert_eq!(first.payload["session_id"], "session-one");
    assert_eq!(first.payload["delta"], "token <REDACTED:test>\n");
    stream.finish().await;
    let mut events = Vec::new();
    while let Ok(event) = receiver.try_recv() {
        events.push(event.payload);
    }
    assert!(events
        .iter()
        .any(|e| e["kind"] == "reasoning" && e["delta"] == "Bearer <REDACTED:token>"));
    assert!(events
        .iter()
        .any(|e| e["kind"] == "text" && e["delta"].as_str().unwrap().starts_with("余下")));
}

#[tokio::test]
async fn llm_client_from_net_client_uses_configured_doh_and_refuses_redirects() {
    use super::{profile, prompt::make_prompt, user};
    use crate::llm::LlmClient;
    use axum::routing::{get, post};
    use axum::{Json, Router};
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
    let mut prof = profile(ReasoningReplayPolicy::Omit);
    prof.base_url = format!("http://llm-test.invalid:{llm_port}/v1");
    let prompt = make_prompt(&redactor);
    let history = [user("t1", "hi")];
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
