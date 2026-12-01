//! `/models` 列表提取与流式 2 MiB 响应上限单测（P1-15）。

use super::*;

#[test]
fn extract_models_handles_deepseek_openai_and_ollama_payloads() {
    let ds = json!({
        "object": "list",
        "data": [
            { "id": "deepseek-chat", "owned_by": "deepseek" },
            { "id": "deepseek-reasoner", "owned_by": "deepseek" },
            { "id": "deepseek-flash", "owned_by": "deepseek", "context_length": 1048576 }
        ]
    });
    let list = extract_models(&ds, "https://api.deepseek.com/v1");
    assert_eq!(list[0].id, "deepseek-flash");
    assert_eq!(list[0].context_window, Some(1_048_576));
    assert_eq!(list.len(), 3);

    let ollama = json!({
        "models": [
            { "name": "qwen3:8b" },
            { "name": "deepseek-r1:14b" }
        ]
    });
    let local = extract_models(&ollama, "http://localhost:11434/v1");
    assert_eq!(local.len(), 2);
    assert_eq!(local[0].id, "deepseek-r1:14b");
    assert_eq!(
        models_url("https://api.deepseek.com/v1/chat/completions")
            .unwrap()
            .as_str(),
        "https://api.deepseek.com/v1/models"
    );
    assert_eq!(
        models_v1_fallback_url("https://api.deepseek.com")
            .unwrap()
            .as_str(),
        "https://api.deepseek.com/v1/models"
    );
}

#[tokio::test]
async fn profile_models_rejects_oversize_stream_before_buffering_entire_body() {
    use std::sync::Arc;

    use axum::{body::Body, routing::get, Router};
    use dmc_core::{storage::FsPaths, AppCore, CallRequest};
    use futures_util::stream;

    let chunks_sent = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = Arc::clone(&chunks_sent);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let app = Router::new().route(
            "/v1/models",
            get(move || {
                let counter = Arc::clone(&counter);
                async move {
                    let s = stream::unfold(0usize, move |idx| {
                        let counter = Arc::clone(&counter);
                        async move {
                            if idx >= 512 {
                                return None;
                            }
                            if idx > 33 {
                                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                            }
                            counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                            Some((Ok::<_, std::io::Error>(vec![b'a'; 64 * 1024]), idx + 1))
                        }
                    });
                    Body::from_stream(s)
                }
            }),
        );
        let _ = axum::serve(listener, app).await;
    });

    let tmp = tempfile::tempdir().unwrap();
    let paths = FsPaths::from_roots(tmp.path().join("app"), tmp.path().join("data"));
    let core = Arc::new(AppCore::open(paths).unwrap());
    let bridge = crate::desktop_bridge::DesktopBridge::new(core);
    let res = bridge
        .invoke_desktop(
            CallRequest {
                command: "ai.profile_models".into(),
                params: json!({ "base_url": format!("http://{addr}/v1") }),
                confirm_token: None,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(res["ok"], false);
    assert!(res["message"].as_str().unwrap().contains("体积过大"));
    assert!(chunks_sent.load(std::sync::atomic::Ordering::SeqCst) < 64);
    server.abort();
}
