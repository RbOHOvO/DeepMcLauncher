//! Regression coverage for bounded plugin publication, discovery, framing and process lifetime.

use super::*;
use crate::plugins::{call_mcp_tool, credentials, load_state, save_state, PluginsFileState};
use dmc_core::{ErrorCode, RedactedSecret};
use std::{
    io::{BufRead, Write},
    process::Stdio,
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};

async fn invoke(
    bridge: &DesktopBridge,
    command: &str,
    params: Value,
) -> dmc_core::DmcResult<Value> {
    bridge
        .invoke_desktop(
            CallRequest {
                command: command.into(),
                params,
                confirm_token: None,
            },
            CancellationToken::new(),
        )
        .await
}

#[tokio::test]
async fn failed_publish_and_restart_preserve_old_revision_credential() {
    let (_tmp, core) = test_core();
    let bridge = DesktopBridge::new(core.clone());
    let params = |value: &str, description: String| {
        json!({
            "id":"s","name":"s","transport":{"kind":"http","url":"https://example.org"},
            "secret_entries":[{"key":"X-Auth","value":value}], "description":description,
        })
    };
    invoke(
        &bridge,
        "ai.mcp_upsert",
        params("old-test-value", String::new()),
    )
    .await
    .unwrap();
    let old = load_state(&core).unwrap().mcp_servers.remove(0);
    let old_key = credentials::key(&old);
    let new_key = format!("mcp_secret:s:{}", old.config_rev + 1);
    let get = |key: &str| {
        crate::plugins::load_mcp_secrets_with_binding(&core, key)
            .unwrap()
            .0
    };
    let before = get(&old_key);
    assert_eq!(before["X-Auth"], "old-test-value");
    assert!(invoke(
        &bridge,
        "ai.mcp_upsert",
        params("next-test-value", "\nx".repeat(2 * 1024 * 1024))
    )
    .await
    .is_err());
    assert_eq!(get(&old_key), before);
    assert!(get(&new_key).is_empty());
    assert_eq!(load_state(&core).unwrap().mcp_servers[0], old);

    // Simulate a crash after staging a new entry but before publishing the manifest.
    core.db()
        .unwrap()
        .set_with_ttl(
            "ai:mcp_pending_credentials",
            &json!({"id":"s","previous":old_key,"staged":new_key}).to_string(),
            None,
        )
        .unwrap();
    core.vault()
        .unwrap()
        .set(
            &new_key,
            RedactedSecret::new(r#"{"X-Auth":"next-test-value"}"#),
        )
        .unwrap();
    assert_eq!(
        get(&credentials::key(
            &load_state(&core).unwrap().mcp_servers[0]
        )),
        before
    );
    credentials::recover(&core).unwrap();
    assert!(get(&new_key).is_empty());
    assert_eq!(get(&old_key), before);
}

#[test]
fn oversized_escaped_skill_manifest_preserves_last_readable_bytes() {
    let (_tmp, core) = test_core();
    let mut state = PluginsFileState::default();
    save_state(&core, &state).unwrap();
    let path = core.paths().unwrap().app_dir.join("ai_plugins.json");
    let before = std::fs::read(&path).unwrap();
    state.skills.push(
        serde_json::from_value(json!({
            "id":"s","name":"s","instructions":"\n".repeat(2*1024*1024)
        }))
        .unwrap(),
    );
    assert_eq!(
        save_state(&core, &state).unwrap_err().code,
        ErrorCode::InvalidParams
    );
    assert_eq!(std::fs::read(path).unwrap(), before);
    assert!(load_state(&core).unwrap().skills.is_empty());
}

#[tokio::test]
async fn create_only_checks_generated_skill_and_mcp_ids_under_lock() {
    let (_tmp, core) = test_core();
    let bridge = DesktopBridge::new(core.clone());
    for (cmd, mut params) in [
        (
            "ai.skill_upsert",
            json!({"name":"example","instructions":"first"}),
        ),
        (
            "ai.mcp_upsert",
            json!({"name":"example","transport":{"kind":"stdio","command":"example"}}),
        ),
    ] {
        params["create_only"] = true.into();
        let (a, b) = tokio::join!(
            invoke(&bridge, cmd, params.clone()),
            invoke(&bridge, cmd, params.clone())
        );
        assert_ne!(a.is_ok(), b.is_ok());
        assert_eq!(
            a.err().or_else(|| b.err()).unwrap().code,
            ErrorCode::Conflict
        );
        params.as_object_mut().unwrap().remove("create_only");
        invoke(&bridge, cmd, params).await.unwrap();
    }
}

#[test]
fn mixed_mcp_blocks_keep_annotations_images_and_resources() {
    let blocks = json!([
        {"type":"text","text":"caption","annotations":{"priority":1}},
        {"type":"image","data":"cGl4","mimeType":"image/png"},
        {"type":"resource","resource":{"uri":"a:test","mimeType":"text/plain","text":"entry"}},
    ]);
    for structured in [false, true] {
        let mut result = json!({"content":blocks});
        if structured {
            result["structuredContent"] = json!({"v":1});
        }
        let view = crate::plugins::mcp_proto::normalize_tool_call_result(result, false);
        assert_eq!(view["text"], "caption\n[resource:a:test]\nentry");
        assert_eq!(
            view[if structured {
                "content_blocks"
            } else {
                "content"
            }],
            blocks
        );
        if structured {
            assert_eq!(view["content"], json!({"v":1}));
        }
    }
}

#[test]
fn llm_and_mcp_sse_accept_split_bom_utf8_and_all_line_endings() {
    for sep in ["\r", "\n", "\r\n"] {
        let event = |json: Value| format!("\u{feff}data: {json}{sep}{sep}");
        let bytes = event(json!({"id":7,"result":"中文"})).into_bytes();
        let mut scanner = crate::plugins::mcp_proto::McpSseScanner::new(7);
        let frame = bytes
            .chunks(1)
            .find_map(|b| scanner.push_chunk(b).unwrap())
            .unwrap();
        assert_eq!(frame["result"], "中文");
        let bytes = event(json!({"choices":[{"delta":{"content":"中文"},"finish_reason":"stop"}]}))
            .into_bytes();
        let mut parser = crate::llm_sse::SseParser::default();
        for b in bytes.chunks(1) {
            parser.feed(b).unwrap();
        }
        assert_eq!(parser.finish().unwrap().0.text, "中文");
    }
}

#[tokio::test]
async fn http_pagination_reuses_session_and_notification_rejection_stops_list_and_call() {
    let seen = Arc::new(AtomicUsize::new(0));
    let count = seen.clone();
    let rpc = move |headers: HeaderMap, Json(req): Json<Value>| {
        let count = count.clone();
        async move {
            let init = req["method"] == "initialize";
            if !init {
                assert_eq!(headers.get("mcp-session-id").unwrap(), "session-a");
            }
            let result = match req["method"].as_str().unwrap() {
                "initialize" => json!({}),
                "notifications/initialized" => {
                    return if headers.contains_key("x-reject") {
                        StatusCode::FORBIDDEN
                    } else {
                        StatusCode::ACCEPTED
                    }
                    .into_response()
                }
                "tools/list" => {
                    count.fetch_add(1, Ordering::SeqCst);
                    if req["id"] == 2 {
                        json!({"tools":[{"name":"one"}],"nextCursor":"opaque"})
                    } else {
                        assert_eq!(req["params"]["cursor"], "opaque");
                        json!({"tools":[{"name":"two"}]})
                    }
                }
                _ => {
                    count.fetch_add(1, Ordering::SeqCst);
                    json!({})
                }
            };
            (
                [("mcp-session-id", "session-a")],
                Json(json!({"jsonrpc":"2.0","id":req["id"],"result":result})),
            )
                .into_response()
        }
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let transport = McpTransport::Http {
        url: format!("http://{}/", listener.local_addr().unwrap()),
        header_keys: vec![],
    };
    let server = tokio::spawn(async move {
        axum::serve(listener, Router::new().route("/", post(rpc)))
            .await
            .unwrap();
    });
    let (_tmp, core) = test_core();
    let cancel = CancellationToken::new();
    let res = probe_mcp_server(&core, &transport, &BTreeMap::new(), &cancel)
        .await
        .unwrap();
    assert!(res.ok && !res.truncated);
    assert_eq!(
        res.tools
            .iter()
            .map(|t| t.name.as_str())
            .collect::<Vec<_>>(),
        ["one", "two"]
    );
    let rejected = BTreeMap::from([("x-reject".into(), "1".into())]);
    let res = probe_mcp_server(&core, &transport, &rejected, &cancel)
        .await
        .unwrap();
    assert!(!res.ok && res.message.contains("403"));
    assert!(
        call_mcp_tool(&core, &transport, &rejected, "call", &json!({}), &cancel)
            .await
            .is_err()
    );
    assert_eq!(seen.load(Ordering::SeqCst), 2);
    server.abort();
}

const FIXTURE: &str = "plugins::tests::wave2::paged_stdio_fixture";

#[test]
fn paged_stdio_fixture() {
    let Ok(mode) = std::env::var("DMC_DISCOVERY_TEST") else {
        return;
    };
    let marker = std::path::PathBuf::from(std::env::var_os("DMC_DISCOVERY_MARKER").unwrap());
    if mode == "descendant" {
        std::fs::write(marker.with_extension("ready"), b"").unwrap();
        std::thread::sleep(Duration::from_secs(1));
        std::fs::write(marker, b"leaked").unwrap();
        return;
    }
    for line in std::io::stdin().lock().lines() {
        let req: Value = serde_json::from_str(&line.unwrap()).unwrap();
        let result = match req["method"].as_str().unwrap() {
            "initialize" => json!({}),
            "notifications/initialized" => continue,
            "tools/list" if req["id"] == 2 => {
                json!({"tools":[{"name":"one"}],"nextCursor":"page2"})
            }
            "tools/list" => {
                assert_eq!(req["params"]["cursor"], "page2");
                match mode.as_str() {
                    "tree" | "cancel" => {
                        let mut descendant =
                            std::process::Command::new(std::env::current_exe().unwrap())
                                .args(["--exact", FIXTURE, "--nocapture"])
                                .env("DMC_DISCOVERY_TEST", "descendant")
                                .stdin(Stdio::null())
                                .stdout(Stdio::null())
                                .stderr(Stdio::null())
                                .spawn()
                                .unwrap();
                        std::thread::spawn(move || descendant.wait().unwrap());
                        let until = std::time::Instant::now() + Duration::from_secs(5);
                        while !marker.with_extension("ready").exists() {
                            assert!(std::time::Instant::now() < until);
                            std::thread::sleep(Duration::from_millis(10));
                        }
                        if mode == "cancel" {
                            std::thread::sleep(Duration::from_secs(10));
                        }
                        json!({"tools":[{"name":"two"}]})
                    }
                    "count" => json!({"tools":vec![json!({"name":"t"});128]}),
                    "bytes" => {
                        json!({"tools":[{"name":"large","description":"x".repeat(2*1024*1024)}]})
                    }
                    _ => panic!("unknown fixture"),
                }
            }
            _ => panic!("unknown method"),
        };
        println!(
            "\n{}",
            json!({"jsonrpc":"2.0","id":req["id"],"result":result})
        );
        std::io::stdout().flush().unwrap();
    }
}

#[tokio::test]
async fn stdio_pagination_caps_and_reaps_wrapper_descendants() {
    let (tmp, core) = test_core();
    let transport = McpTransport::Stdio {
        command: std::env::current_exe().unwrap().display().to_string(),
        args: vec!["--exact".into(), FIXTURE.into(), "--nocapture".into()],
        env_keys: vec![],
    };
    let marker = tmp.path().join("leak");
    for (mode, expected, truncated) in
        [("tree", 2, false), ("count", 128, true), ("bytes", 1, true)]
    {
        let env = BTreeMap::from([
            ("DMC_DISCOVERY_TEST".into(), mode.into()),
            ("DMC_DISCOVERY_MARKER".into(), marker.display().to_string()),
        ]);
        let res = probe_mcp_server(&core, &transport, &env, &CancellationToken::new())
            .await
            .unwrap();
        assert!(res.ok, "{}", res.message);
        assert_eq!(res.tools.len(), expected);
        assert_eq!(res.truncated, truncated);
    }
    assert!(marker.with_extension("ready").exists());
    let cancel_marker = tmp.path().join("cancel-leak");
    let env = BTreeMap::from([
        ("DMC_DISCOVERY_TEST".into(), "cancel".into()),
        (
            "DMC_DISCOVERY_MARKER".into(),
            cancel_marker.display().to_string(),
        ),
    ]);
    let cancel = CancellationToken::new();
    let (result, ()) = tokio::join!(probe_mcp_server(&core, &transport, &env, &cancel), async {
        tokio::time::timeout(Duration::from_secs(5), async {
            while !cancel_marker.with_extension("ready").exists() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        cancel.cancel();
    },);
    assert_eq!(result.unwrap_err().code, ErrorCode::Cancelled);
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert!(!cancel_marker.exists(), "descendant survived cancellation");
    assert!(!marker.exists(), "descendant survived wrapper shutdown");
}
