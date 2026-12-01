//! Script model replies in request order and retain the bytes received on the wire.

use std::{
    collections::VecDeque,
    panic::{catch_unwind, AssertUnwindSafe},
    sync::{Arc, Mutex},
};

use axum::{
    body::Bytes,
    extract::State,
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::{net::TcpListener, task::JoinHandle};

use crate::fixture::API_KEY;

type Reply = Box<dyn FnOnce(&Value) -> Value + Send>;

struct Step {
    reply: Reply,
    prompt_tokens: u64,
}

#[derive(Default)]
struct Script {
    steps: VecDeque<Step>,
    raw: Vec<Vec<u8>>,
    failure: Option<String>,
}

pub struct Server {
    pub base: String,
    state: Arc<Mutex<Script>>,
    task: JoinHandle<()>,
}

impl Server {
    pub async fn start() -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("MC E2E tests require permission to bind a loopback port");
        let base = format!("http://{}/v1", listener.local_addr().unwrap());
        let state = Arc::new(Mutex::new(Script::default()));
        let router = Router::new()
            .route("/v1/chat/completions", post(completion))
            .route(
                "/fabric-meta/v2/versions/loader/1.21.1/:loader/profile/json",
                get(async || Json(json!({"mainClass":"fixture.Main","libraries":[]}))),
            )
            .with_state(state.clone());
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self { base, state, task }
    }

    pub fn push(&self, delta: Value) {
        self.with_usage(delta, 128);
    }

    pub fn with_usage(&self, delta: Value, prompt_tokens: u64) {
        self.queue(Box::new(move |_| delta), prompt_tokens);
    }

    pub fn then(&self, reply: impl FnOnce(&Value) -> Value + Send + 'static) {
        self.queue(Box::new(reply), 128);
    }

    fn queue(&self, reply: Reply, prompt_tokens: u64) {
        self.state.lock().unwrap().steps.push_back(Step {
            reply,
            prompt_tokens,
        });
    }

    pub fn raw(&self) -> Vec<Vec<u8>> {
        self.state.lock().unwrap().raw.clone()
    }

    pub fn last(&self) -> Value {
        serde_json::from_slice(
            self.state
                .lock()
                .unwrap()
                .raw
                .last()
                .expect("no model request"),
        )
        .unwrap()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
        if !std::thread::panicking() {
            let state = self.state.lock().unwrap();
            assert!(
                state.failure.is_none(),
                "mock request failed: {:?}",
                state.failure
            );
            assert!(
                state.steps.is_empty(),
                "model left {} scripted replies unused",
                state.steps.len()
            );
        }
    }
}

async fn completion(
    State(script): State<Arc<Mutex<Script>>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let bearer = format!("Bearer {API_KEY}");
    let step = {
        let mut state = script.lock().unwrap();
        state.raw.push(body.to_vec());
        if state.failure.is_some() {
            return (StatusCode::BAD_REQUEST, "script already failed").into_response();
        }
        if headers
            .get(header::AUTHORIZATION)
            .and_then(|h| h.to_str().ok())
            != Some(&bearer)
        {
            state.failure = Some("missing fixture credential".into());
            return (StatusCode::UNAUTHORIZED, "missing fixture credential").into_response();
        }
        let Some(step) = state.steps.pop_front() else {
            state.failure = Some(format!("unexpected model request {}", state.raw.len()));
            return (StatusCode::BAD_REQUEST, "unexpected extra model request").into_response();
        };
        step
    };
    let req: Value = serde_json::from_slice(&body).unwrap();
    // A failed assertion in an Axum connection task must also fail the owning test,
    // even when the model client could otherwise retry or use its compaction fallback.
    let mut delta = match catch_unwind(AssertUnwindSafe(|| (step.reply)(&req))) {
        Ok(reply) => reply,
        Err(payload) => {
            let reason = payload
                .downcast_ref::<String>()
                .map(String::as_str)
                .or_else(|| payload.downcast_ref::<&str>().copied())
                .unwrap_or("script assertion failed");
            script.lock().unwrap().failure = Some(reason.to_owned());
            return (StatusCode::BAD_REQUEST, reason.to_owned()).into_response();
        }
    };
    if req["stream"] != true {
        return Json(json!({"choices":[{"index":0, "message":{"role":"assistant","content":delta["content"]},"finish_reason":"stop"}]})).into_response();
    }
    if delta.get("reasoning_content").is_none() {
        delta["reasoning_content"] = json!("Checked the fixture evidence.");
    }
    let reason = delta
        .as_object_mut()
        .and_then(|m| m.remove("fixture_finish_reason"));
    let finish = if let Some(reason) = reason.as_ref().and_then(Value::as_str) {
        reason
    } else if delta.get("tool_calls").is_some() {
        "tool_calls"
    } else {
        "stop"
    };
    let frame = json!({
        "choices":[{"index":0,"delta":delta,"finish_reason":finish}],
        "usage":{"prompt_tokens":step.prompt_tokens,"completion_tokens":8,"total_tokens":step.prompt_tokens+8}
    });
    (
        [(header::CONTENT_TYPE, "text/event-stream")],
        format!("data: {frame}\n\ndata: [DONE]\n\n"),
    )
        .into_response()
}

pub fn done(text: &str) -> Value {
    json!({"content":text})
}

pub fn batch(calls: Vec<Value>) -> Value {
    json!({"tool_calls":calls})
}

pub fn call(index: usize, id: &str, cmd: &str, args: Value) -> Value {
    json!({"index":index,"id":id,"type":"function","function":{
        "name":dmc_ai::tools::encode_tool_name(cmd),"arguments":args.to_string()
    }})
}

pub fn result(request: &Value, id: &str) -> Value {
    let msg = request["messages"]
        .as_array()
        .unwrap()
        .iter()
        .rev()
        .find(|m| m["role"] == "tool" && m["tool_call_id"] == id)
        .unwrap_or_else(|| panic!("missing tool reply for {id}"));
    serde_json::from_str(msg["content"].as_str().unwrap()).unwrap()
}

/// Hash the actual transmitted tools array, retaining whitespace and object key order.
pub fn layer1(raw: &[u8]) -> String {
    #[derive(serde::Deserialize)]
    struct WireBody<'a> {
        messages: Vec<Value>,
        #[serde(borrow)]
        tools: &'a serde_json::value::RawValue,
    }
    let req: WireBody<'_> = serde_json::from_slice(raw).unwrap();
    let system = &req.messages[0];
    assert_eq!(system["role"], "system");
    let mut hash = Sha256::new();
    hash.update(system["content"].as_str().unwrap().as_bytes());
    hash.update(b"\n");
    hash.update(req.tools.get().as_bytes());
    hex::encode(hash.finalize())
}

#[tokio::test]
async fn text_finish_reasons_survive_streaming_and_history() {
    let h = crate::fixture::Harness::new().await;
    let server = Server::start().await;
    h.connect(&server).await;
    for (reason, status, marker) in [
        ("length", "truncated", "输出上限"),
        ("content_filter", "content_filtered", "已过滤"),
    ] {
        let mut events = h.core.events().subscribe();
        server.push(json!({"content":"partial","fixture_finish_reason":reason}));
        let turn = h.send(reason, "answer", "default", None).await;
        assert_eq!(turn["status"]["kind"], status);
        assert!(turn["text"].as_str().unwrap().contains(marker));
        let mut streamed = String::new();
        while let Ok(event) = events.try_recv() {
            if event.topic == "ai.stream_delta" && event.payload["kind"] == "text" {
                streamed.push_str(event.payload["delta"].as_str().unwrap());
            }
        }
        assert_eq!(streamed, turn["text"].as_str().unwrap());
        let rows = crate::recovery::journal(&h, reason);
        let reply = rows
            .iter()
            .rev()
            .find(|v| v["type"] == "assistant_text")
            .unwrap();
        assert_eq!(reply["finish_reason"], reason);
        assert_eq!(reply["text"], turn["text"]);
    }
}
