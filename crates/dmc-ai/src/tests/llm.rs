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
        (
            json!({"prompt_cache_hit_tokens":42,"prompt_cache_miss_tokens":18}),
            (Some(42), Some(18), None),
        ),
        (
            json!({"prompt_tokens_details":{"cached_tokens":24}}),
            (None, None, Some(24)),
        ),
    ] {
        let mut parser = SseParser::new(CancellationToken::new());
        parser.feed(b": ping\ndata: {\"choices\":[\ndata: {\"delta\":{\"content\":\"abc\"},\"finish_reason\":\"stop\"}]}\n\n").unwrap();
        parser.feed(sse(json!({"usage":usage})).as_bytes()).unwrap();
        let (response, _) = parser.finish().unwrap();
        let usage = response.usage.unwrap();
        assert_eq!(
            (
                usage.prompt_cache_hit_tokens,
                usage.prompt_cache_miss_tokens,
                usage.cached_tokens
            ),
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
        events.push(event.payload.clone());
    }
    assert!(events
        .iter()
        .any(|e| e["kind"] == "reasoning" && e["delta"] == "Bearer <REDACTED:token>"));
    assert!(events
        .iter()
        .any(|e| e["kind"] == "text" && e["delta"].as_str().unwrap().starts_with("余下")));
}

#[tokio::test]
async fn mock_step_and_tool_batch_emit_typed_stream_events() {
    use std::{fs, sync::Arc};

    use crate::diary::SessionScope;
    use crate::llm::publish_usage;
    use crate::scheduler::{ToolBatch, ToolBatchScheduler};
    use crate::tools::FrozenTools;
    use crate::undo::TurnUndoTracker;
    use crate::{AiStreamDelta, AiStreamDeltaEvent};
    use dmc_core::{storage::FsPaths, AppCore};

    let temp = tempfile::tempdir().unwrap();
    let core = Arc::new(
        AppCore::open(FsPaths::from_roots(
            temp.path().join("app"),
            temp.path().join("data"),
        ))
        .unwrap(),
    );
    core.create_instance(&super::instance("stream_instance"))
        .await
        .unwrap();
    let root = core.instance_dir("stream_instance").unwrap();
    fs::create_dir_all(root.join("config")).unwrap();
    fs::write(root.join("config/test.toml"), "count = 0").unwrap();
    let workbench = crate::AiWorkbench::new(Arc::clone(&core));
    let mut session = workbench
        .open_or_create_session(&SessionScope::Global, "stream_session")
        .unwrap();
    let mut events = core.events().subscribe();
    let turn = ChatTurn {
        session_id: "stream_session",
        turn_id: "stream_turn",
        diary_events: &[],
        goal_progress: None,
    };
    let cancel = CancellationToken::new();
    let mut parser = SseParser::new(cancel.clone());
    let mut publisher = SafeDeltas::new(core.redactor(), core.events(), &turn);
    let chunk = sse(json!({
        "choices":[{"index":0,"delta":{
            "content":"正文\n", "reasoning_content":"思考\n",
            "tool_calls":[{"index":0,"id":"edit","function":{"name":"workspace__edit",
              "arguments":r#"{"instance_id":"stream_instance","rel_path":"config/test.toml","old":"0","new":"1"}"#}}]
        },"finish_reason":"tool_calls"}],
        "usage":{"prompt_tokens":20,"completion_tokens":4,"total_tokens":24,"prompt_tokens_details":{"cached_tokens":10}}
    }));
    publisher.push(parser.feed(chunk.as_bytes()).unwrap());
    publisher.push(parser.feed(b"data: [DONE]\n\n").unwrap());
    let (response, tail) = parser.finish().unwrap();
    publisher.push(tail);
    publisher.finish().await;
    publish_usage(
        core.redactor(),
        core.events(),
        &turn,
        response.usage.unwrap(),
    );
    let scheduler = ToolBatchScheduler::new(Arc::clone(&core), FrozenTools::build_default());
    let mut undo = TurnUndoTracker::new(turn.turn_id);
    scheduler
        .run_batch(
            ToolBatch {
                session_id: turn.session_id,
                turn_id: turn.turn_id,
                calls: &response.tool_calls,
            },
            &mut session.diary,
            &mut undo,
            cancel,
        )
        .await
        .unwrap();

    let mut observed = std::collections::BTreeSet::new();
    while let Ok(event) = events.try_recv() {
        if event.topic != TOPIC_AI_STREAM_DELTA {
            continue;
        }
        let kind = event.payload["kind"].as_str().unwrap().to_owned();
        let decoded: AiStreamDeltaEvent = serde_json::from_value(event.payload.clone()).unwrap();
        assert_eq!(decoded.session_id, turn.session_id);
        assert_eq!(decoded.turn_id, turn.turn_id);
        match decoded.delta {
            AiStreamDelta::Usage { usage } => {
                assert_eq!(
                    (
                        usage.prompt_tokens,
                        usage.completion_tokens,
                        usage.total_tokens,
                        usage.cached_tokens
                    ),
                    (20, 4, 24, Some(10))
                );
            }
            AiStreamDelta::ToolResult { status, .. } => {
                assert_eq!(status, crate::diary::ToolResultStatus::Ok)
            }
            AiStreamDelta::TurnSnapshotRef {
                turn_snapshot_ref,
                can_undo,
            } => {
                assert_eq!(turn_snapshot_ref.last_rev, 1);
                assert!(can_undo);
            }
            _ => {}
        }
        observed.insert(kind);
    }
    assert_eq!(
        observed.into_iter().collect::<Vec<_>>(),
        [
            "reasoning",
            "text",
            "tool_call",
            "tool_result",
            "turn_snapshot_ref",
            "usage"
        ]
    );
}

#[tokio::test]
async fn unknown_model_tool_name_never_reaches_stream_subscribers() {
    use std::{collections::BTreeSet, sync::Arc};

    use crate::diary::SessionScope;
    use crate::scheduler::{ToolBatch, ToolBatchScheduler};
    use crate::tools::FrozenTools;
    use crate::undo::TurnUndoTracker;
    use dmc_core::{storage::FsPaths, AppCore};

    let temp = tempfile::tempdir().unwrap();
    let core = Arc::new(
        AppCore::open(FsPaths::from_roots(
            temp.path().join("app"),
            temp.path().join("data"),
        ))
        .unwrap(),
    );
    let secret = "registered-secret-in-tool";
    core.redactor().register("test", secret);
    let workbench = crate::AiWorkbench::new(Arc::clone(&core));
    let mut session = workbench
        .open_or_create_session(&SessionScope::Global, "unknown_tool")
        .unwrap();
    let cancel = CancellationToken::new();
    let mut parser = SseParser::new(cancel.clone());
    let chunk = sse(json!({
        "choices": [{ "index": 0, "delta": {
            "tool_calls": [{ "index": 0, "id": "call", "function": {
                "name": format!("unknown-{secret}"), "arguments": "{}"
            }}]
        }, "finish_reason": "tool_calls" }]
    }));
    parser.feed(chunk.as_bytes()).unwrap();
    parser.feed(b"data: [DONE]\n\n").unwrap();
    let (response, _) = parser.finish().unwrap();
    assert!(response.tool_calls[0].name.contains(secret));

    let mut events = core.events().subscribe();
    let scheduler = ToolBatchScheduler::new(Arc::clone(&core), FrozenTools::build_default());
    scheduler
        .run_batch(
            ToolBatch {
                session_id: "unknown_tool",
                turn_id: "turn",
                calls: &response.tool_calls,
            },
            &mut session.diary,
            &mut TurnUndoTracker::new("turn"),
            cancel,
        )
        .await
        .unwrap();

    let mut published = BTreeSet::new();
    while let Ok(event) = events.try_recv() {
        if event.topic == TOPIC_AI_STREAM_DELTA {
            assert!(!event.payload.to_string().contains(secret));
            assert_eq!(event.payload["tool_name"], "<unknown_tool>");
            published.insert(event.payload["kind"].as_str().unwrap().to_owned());
        }
    }
    assert_eq!(
        published,
        ["tool_call".to_owned(), "tool_result".to_owned()].into()
    );
}

#[tokio::test]
async fn slow_http_error_body_respects_cancellation_immediately() {
    use std::convert::Infallible;
    use std::time::Duration;

    use axum::body::Body;
    use axum::http::StatusCode;
    use axum::response::IntoResponse;
    use axum::routing::post;
    use axum::Router;
    use futures_util::stream;

    use crate::llm::LlmClient;
    use crate::prompt::{HostSummary, Prompt};
    use crate::tools::FrozenTools;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let app = Router::new().route(
            "/v1/chat/completions",
            post(|| async {
                // HTTP 400 (non-retryable) whose error body stalls forever after first byte.
                let body_stream =
                    stream::once(async { Ok::<_, Infallible>(b"{\"error\":".as_slice()) })
                        .chain(stream::pending());
                (StatusCode::BAD_REQUEST, Body::from_stream(body_stream)).into_response()
            }),
        );
        let _ = axum::serve(listener, app).await;
    });
    use futures_util::StreamExt;

    let redactor = Redactor::with_home("");
    let client = LlmClient::new(redactor.clone(), EventBus::default()).unwrap();
    let prompt = Prompt::new(
        FrozenTools::build_default(),
        &HostSummary {
            os: "test".into(),
            chip: "test".into(),
            memory_mib: 1024,
        },
        None,
        None,
        &redactor,
    )
    .unwrap();
    let mut profile = super::profile(dmc_core::ReasoningReplayPolicy::Omit);
    profile.base_url = format!("http://{addr}/v1");
    profile.model_id = "gpt-4o".into();
    let events = [super::user("t1", "hello")];
    let turn = ChatTurn {
        session_id: "s",
        turn_id: "t1",
        diary_events: &events,
        goal_progress: None,
    };
    let cancel = CancellationToken::new();
    let trigger = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(80)).await;
        trigger.cancel();
    });
    let err = tokio::time::timeout(
        Duration::from_secs(2),
        client.stream_chat(&profile, None, &prompt, &turn, &cancel),
    )
    .await
    .expect("stalled HTTP error body read must cancel promptly")
    .unwrap_err();
    assert_eq!(err.code, ErrorCode::Cancelled);

    server.abort();
}
