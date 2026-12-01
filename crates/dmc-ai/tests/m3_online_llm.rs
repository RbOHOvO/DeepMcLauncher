//! 通过本机 Axum 双模型端点验证真实 SSE、Thinking 回放、异常续聊与产物分页。

mod common;
#[path = "desktop_bridge/online.rs"]
mod desktop_bridge;
#[path = "common/llm_transport.rs"]
mod llm_transport;

use std::{
    collections::BTreeMap,
    fs,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    extract::State,
    http::{header::CONTENT_TYPE, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use dmc_ai::diary::{DiaryEvent, FeedbackDecision, SessionScope, ToolResultStatus};
use dmc_ai::runtime::{RunTurnRequest, RunTurnStatus};
use dmc_ai::AiWorkbench;
use dmc_core::{AiProfileMeta, AppCore, ReasoningReplayPolicy};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use common::Fixture;

const INSTANCE: &str = "online-fixture";

#[derive(Default)]
struct MockState {
    seen: BTreeMap<String, usize>,
    errors: Vec<String>,
}

type ServerState = Arc<Mutex<MockState>>;

async fn completions(State(state): State<ServerState>, Json(request): Json<Value>) -> Response {
    let model = request["model"].as_str().unwrap_or_default();
    let mut state = state.lock().unwrap();
    let step = state.seen.entry(model.to_owned()).or_default();
    let index = *step;
    *step += 1;
    match answer(model, index, &request) {
        Ok(answer) => (
            [(CONTENT_TYPE, "text/event-stream")],
            format!("data: {}\n\ndata: [DONE]\n\n", answer),
        )
            .into_response(),
        Err(error) => {
            state.errors.push(format!("{model} 第 {index} 步：{error}"));
            (StatusCode::BAD_REQUEST, error).into_response()
        }
    }
}

fn answer(model: &str, step: usize, request: &Value) -> Result<Value, &'static str> {
    let deepseek = match model {
        "deepseek-reasoner" => true,
        "gpt-4o-mini" => false,
        _ => return Err("未知模型"),
    };
    let messages = request["messages"].as_array().ok_or("缺少消息")?;
    let tools = request["tools"].as_array().ok_or("缺少冻结工具表")?;
    if tools.len() < 15 || request["stream"] != true {
        return Err("冻结工具表或流式标志无效");
    }
    let user_turns = messages
        .iter()
        .filter(|message| {
            message["role"] == "user"
                && !message["content"]
                    .as_str()
                    .is_some_and(|text| text.starts_with("当前目标进度\n"))
        })
        .count();
    if user_turns != if step >= 3 { 2 } else { 1 } {
        return Err("用户轮次历史有误");
    }
    let mut assistant = None;
    let mut pending = std::collections::VecDeque::new();
    for msg in messages {
        if msg["role"] == "tool" {
            if pending.pop_front() != msg["tool_call_id"].as_str() {
                return Err("工具结果顺序或调用 ID 不匹配");
            }
        } else if !pending.is_empty() {
            return Err("助手批次未闭合");
        }
        if msg["role"] == "assistant" {
            if !deepseek && msg.get("reasoning_content").is_some() {
                return Err("常规模型收到未剥离的思考链");
            }
            if let Some(calls) = msg["tool_calls"].as_array() {
                if deepseek && msg["reasoning_content"].as_str().is_none_or(str::is_empty) {
                    return Err("Thinking 模式缺少历史 reasoning_content");
                }
                pending.extend(
                    calls
                        .iter()
                        .map(|call| call["id"].as_str().unwrap_or_default()),
                );
                assistant = Some(msg);
            }
        }
    }
    if !pending.is_empty() {
        return Err("存在悬空调用");
    }
    if deepseek
        && step >= 3
        && !messages
            .iter()
            .any(|message| message["reasoning_content"] == "Thinking step 0")
    {
        return Err("第二轮丢失第一轮思考链");
    }

    let delta = match step {
        0 => json!({"tool_calls": [
            call(0, "instance.list", json!({})),
            call(1, "workspace.read", json!({
                "instance_id": INSTANCE, "rel_path": "config/diagnostic.txt", "limit_lines": 320,
            })),
        ]}),
        1 => {
            if assistant
                .and_then(|msg| msg["tool_calls"].as_array())
                .map_or(0, Vec::len)
                != 2
            {
                return Err("未同时重放首次并行调用");
            }
            let artifact = result(messages, "provider_1")?;
            let data = &artifact["summary"];
            let id = data["artifact_id"]
                .as_str()
                .ok_or("未外置超过 10 KiB 的工具结果")?;
            if data["total_lines"] != 320
                || data["preview_lines"].as_array().is_none_or(Vec::is_empty)
            {
                return Err("产物摘要缺少行数或预览");
            }
            json!({"tool_calls": [call(2, "artifact.read", json!({
                "artifact_id": id, "offset_line": 37, "limit_lines": 3,
            }))]})
        }
        2 => {
            let page = result(messages, "provider_2")?;
            if page["offset_line"] != 37
                || page["total_lines"] != 320
                || page["lines"]
                    .as_array()
                    .is_none_or(|lines| lines.len() != 3)
                || !page["lines"][0]
                    .as_str()
                    .unwrap_or_default()
                    .starts_with("line 037")
            {
                return Err("分页读回缺失或范围错误");
            }
            json!({"content": "第一轮完成"})
        }
        3 => {
            let synthetic = result(messages, "crash_pending")?;
            if synthetic["error"]["code"] != "INTERRUPTED" {
                return Err("未合成 INTERRUPTED");
            }
            json!({"tool_calls": [
                call(3, "instance.list", json!({})),
                call(4, "goal.update", json!({"goal": "恢复", "progress": "已完成"})),
            ]})
        }
        4 => {
            if result(messages, "provider_4")?["progress"] != "已完成" {
                return Err("重启后工具结果缺失");
            }
            if !messages.last().is_some_and(|message| {
                message["role"] == "user"
                    && message["content"].as_str().is_some_and(|text| {
                        text.starts_with("当前目标进度\n") && text.contains("已完成")
                    })
            }) {
                return Err("目标进度没有在工具批次闭合后单独追加");
            }
            json!({"content": "第二轮完成"})
        }
        _ => return Err("模型被意外多次调用"),
    };
    let mut delta = delta;
    if deepseek {
        delta["reasoning_content"] = json!(format!("Thinking step {step}"));
    }
    let finish = if delta.get("tool_calls").is_some() {
        "tool_calls"
    } else {
        "stop"
    };
    Ok(
        json!({"choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
        "usage": {"prompt_tokens": 200, "completion_tokens": 15, "total_tokens": 215}}),
    )
}

fn call(id: usize, name: &str, args: Value) -> Value {
    let index = usize::from(matches!(id, 1 | 4));
    let call = common::call(index, name, args);
    json!({
        "index": call.index, "id": format!("provider_{id}"), "type": "function",
        "function": {"name": call.name, "arguments": call.arguments.to_string()},
    })
}

fn result(messages: &[Value], id: &str) -> Result<Value, &'static str> {
    let raw = messages
        .iter()
        .find(|message| message["tool_call_id"] == id)
        .and_then(|message| message["content"].as_str())
        .ok_or("缺少预期工具结果")?;
    serde_json::from_str(raw).map_err(|_| "工具结果 JSON 无效")
}

async fn run_model(base: &str, model: &str) {
    let f = Fixture::new();
    let root = f.instance(INSTANCE).await;
    let large: String = (0..320)
        .map(|line| format!("line {line:03} {}\n", "diagnostic".repeat(15)))
        .collect();
    fs::write(root.join("config/diagnostic.txt"), large).unwrap();
    let mut config = f.core.config_snapshot().await;
    config.ai_enabled = true;
    config.ai_profiles = vec![AiProfileMeta {
        id: "mock".into(),
        name: "测试模型".into(),
        base_url: base.into(),
        model_id: model.into(),
        cred_key: String::new(),
        role: "primary".into(),
        context_window: 65_536,
        reasoning_replay_policy: ReasoningReplayPolicy::Auto,
        is_active: true,
    }];
    f.core.save_config(config).await.unwrap();

    let scope = SessionScope::Instance {
        instance_id: INSTANCE.into(),
    };
    let request = |text: &str| RunTurnRequest {
        session_id: "online".into(),
        scope: scope.clone(),
        text: text.into(),
        images: Vec::new(),
        attached_run_id: None,
        profile_id: None,
        host_summary: None,
        mode: dmc_ai::HarnessMode::Default,
        effort: dmc_ai::ReasoningEffort::Auto,
    };
    let wb = AiWorkbench::new(Arc::clone(&f.core));
    let first = wb
        .run_user_turn(request("读取诊断"), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(first.status, RunTurnStatus::Completed);
    assert_eq!(first.text, "第一轮完成");
    let mut session = wb.open_session(&scope, "online").unwrap();
    let turn_id = first.turn_id;
    session
        .diary
        .append(&DiaryEvent::AssistantReasoning {
            turn_id: turn_id.clone(),
            reasoning_content: "Thinking before crash".into(),
            redacted: false,
            duration_ms: 10,
            created_at: 1,
        })
        .unwrap();
    session
        .diary
        .append(&DiaryEvent::AssistantText {
            finish_reason: None,
            turn_id: turn_id.clone(),
            text: String::new(),
            usage: None,
            created_at: 1,
        })
        .unwrap();
    session
        .diary
        .append(&DiaryEvent::ToolCall {
            turn_id: turn_id.clone(),
            call_id: "crash_pending".into(),
            call_index: 0,
            tool_name: "workspace.edit".into(),
            arguments: json!({
                "instance_id": INSTANCE, "rel_path": "config/settings.toml", "old": "0", "new": "9",
            }),
            created_at: 1,
        })
        .unwrap();
    session
        .diary
        .append(&DiaryEvent::FeedbackRequested {
            turn_id,
            request_id: "crash_card".into(),
            card_kind: "approval".into(),
            payload: Value::Null,
            created_at: 1,
        })
        .unwrap();
    drop(session);
    drop(wb);
    let Fixture { _temp: temp, core } = f;
    drop(core);

    let core = Arc::new(AppCore::open(Fixture::paths(&temp)).unwrap());
    let wb = AiWorkbench::new(core);
    let resumed = wb.resume_session(&scope, "online").unwrap();
    assert!(resumed.events.iter().any(|event| matches!(event,
        DiaryEvent::ToolResult { call_id, status: ToolResultStatus::Interrupted, synthetic: true, .. }
        if call_id == "crash_pending")));
    assert!(resumed.events.iter().any(|event| matches!(event,
        DiaryEvent::FeedbackResolved { request_id, decision: FeedbackDecision::Interrupted, .. }
        if request_id == "crash_card")));
    drop(resumed);
    let second = wb
        .run_user_turn(request("恢复并继续"), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(second.status, RunTurnStatus::Completed);
    assert_eq!(second.text, "第二轮完成");
    assert_eq!(
        fs::read_to_string(root.join("config/settings.toml")).unwrap(),
        "value = 0"
    );
    assert_eq!(wb.core().load_instance(INSTANCE).unwrap().mutation_rev, 0);
}

#[tokio::test]
async fn counterexample_5_deepseek_thinking_and_openai_multiturn_parallel_tools_and_crash_resume() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("此集成测试需要在允许绑定本机端口的宿主机运行");
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let state = Arc::new(Mutex::new(MockState::default()));
    let app = Router::new()
        .route("/v1/chat/completions", post(completions))
        .with_state(Arc::clone(&state));
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    tokio::time::timeout(Duration::from_secs(30), async {
        run_model(&base, "deepseek-reasoner").await;
        run_model(&base, "gpt-4o-mini").await;
    })
    .await
    .unwrap();
    server.abort();
    let state = state.lock().unwrap();
    assert!(state.errors.is_empty(), "{:?}", state.errors);
    assert_eq!(state.seen.get("deepseek-reasoner"), Some(&5));
    assert_eq!(state.seen.get("gpt-4o-mini"), Some(&5));
}

#[test]
fn mock_rejects_missing_thinking_history_before_host_run() {
    let request = json!({
        "stream": true, "tools": vec![Value::Null; 20], "messages": [
            {"role": "user", "content": "turn 1"},
            {"role": "assistant", "tool_calls": [{"id": "call_old"}]},
            {"role": "tool", "tool_call_id": "call_old", "content": "{}"},
            {"role": "user", "content": "turn 2"},
        ],
    });
    assert_eq!(
        answer("deepseek-reasoner", 3, &request).unwrap_err(),
        "Thinking 模式缺少历史 reasoning_content"
    );
}
