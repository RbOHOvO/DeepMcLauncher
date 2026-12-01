//! 通过真实日记、工作台与请求组装验证 MCP 工具表的会话边界，无需启动模型服务。

use std::{fs, sync::Arc};

use dmc_core::{storage::FsPaths, AppCore, ReasoningReplayPolicy};
use serde_json::{json, Value};

use super::AiWorkbench;
use crate::diary::{DiaryEvent, SessionDiary, SessionScope};
use crate::diary_resume::ResumedSession;
use crate::llm::{build_chat_request, ChatTurn};
use crate::plugins::{save_state, PluginsFileState};
use crate::prompt::Prompt;

const MOCK_SECRET: &str = "secret-from-tool-description-fixture";
const PRIVATE_ARG: &str = "private-command-argument-fixture";

fn configure_servers(core: &AppCore, names: &[&str]) {
    let servers: Vec<_> = names
        .iter()
        .map(|name| {
            json!({
                "id": name, "name": name, "enabled": true,
                "transport": {"kind":"stdio", "command":"test-mcp-stub", "args":[PRIVATE_ARG]},
                "read_only": true, "config_rev": 1, "tools_synced_rev": 1,
                "discovered_tools": [{
                    "name": "search", "description": MOCK_SECRET, "read_only": true,
                    "input_schema": {"type":"object", "properties":{"q":{"type":"string"}}}
                }]
            })
        })
        .collect();
    let state: PluginsFileState = serde_json::from_value(json!({"mcp_servers": servers})).unwrap();
    save_state(core, &state).unwrap();
}

fn chat_request(
    wb: &AiWorkbench,
    session: &ResumedSession,
    id: &str,
    turn: &str,
) -> (Prompt, Value) {
    let prompt = wb
        .freeze_prompt_readonly(&SessionScope::Global, &session.events)
        .unwrap();
    let body = build_chat_request(
        &crate::tests::profile(ReasoningReplayPolicy::Omit),
        &prompt,
        &ChatTurn {
            session_id: id,
            turn_id: turn,
            diary_events: &session.events,
            goal_progress: None,
        },
        wb.core().redactor(),
    )
    .unwrap()
    .body;
    assert_eq!(
        prompt.tools_json(),
        serde_json::to_vec(&body["tools"]).unwrap()
    );
    (prompt, body)
}

fn has_tool(body: &Value, name: &str) -> bool {
    body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|tool| tool["function"]["name"] == name)
}

fn enter_turn(session: &mut ResumedSession, turn: &str) {
    session
        .diary
        .append(&DiaryEvent::UserInput {
            turn_id: turn.into(),
            text: turn.into(),
            attached_run_id: None,
            mode: None,
            images: vec![],
            created_at: 1,
        })
        .unwrap();
    session.refresh_events().unwrap();
}

#[tokio::test]
async fn turns_restart_and_forks_use_the_published_tool_prefix() {
    let dir = tempfile::tempdir().unwrap();
    let paths = FsPaths::from_roots(dir.path().join("app"), dir.path().join("data"));
    let core = Arc::new(AppCore::open(paths.clone()).unwrap());
    core.redactor().register("api_key", MOCK_SECRET);
    configure_servers(&core, &["wiki"]);
    let wb = AiWorkbench::new(core.clone());
    let scope = SessionScope::Global;
    let mut first = wb.open_or_create_session(&scope, "original").unwrap();
    enter_turn(&mut first, "turn_1");
    let (prefix, request) = chat_request(&wb, &first, "original", "turn_1");
    assert!(has_tool(&request, "mcp__wiki__search"));
    assert!(has_tool(&request, "mc__preflight"));
    assert!(has_tool(&request, "mod__bisect"));
    assert!(!has_tool(&request, "mcp__atlas__search"));
    let journal = fs::read_to_string(first.diary.path()).unwrap();
    assert!(!journal.contains(MOCK_SECRET));
    assert!(!journal.contains(PRIVATE_ARG));
    assert!(journal.contains("manifest_sha256"));
    drop(first);

    // 已发布的同一会话只追加第 2 轮；模型实际收到的系统规则与工具字节仍与首轮一致。
    configure_servers(&core, &["wiki", "atlas"]);
    let mut second = wb.open_or_create_session(&scope, "original").unwrap();
    enter_turn(&mut second, "turn_2");
    let (next_prefix, next_request) = chat_request(&wb, &second, "original", "turn_2");
    assert_eq!(request["messages"][0], next_request["messages"][0]);
    assert_ne!(
        request["messages"].as_array().unwrap().last(),
        next_request["messages"].as_array().unwrap().last()
    );
    assert_eq!(
        prefix.layer1_prefix_bytes(),
        next_prefix.layer1_prefix_bytes()
    );
    assert_eq!(prefix.tools_json(), next_prefix.tools_json());
    // 同一个工作台复用预编码分配；保留首轮 Prompt 可防止分配器重用地址造成假阳性。
    assert!(std::ptr::eq(prefix.tools_json(), next_prefix.tools_json()));
    drop(second);
    drop(wb);
    drop(core);

    // 换一套核心、脱敏器与内存缓存，只允许从磁盘恢复先前公开的工具。
    let core = Arc::new(AppCore::open(paths).unwrap());
    core.redactor().register("api_key", MOCK_SECRET);
    let wb = AiWorkbench::new(core);
    let original = wb.open_session(&scope, "original").unwrap();
    let (restored, _) = chat_request(&wb, &original, "original", "turn_2");
    assert_eq!(prefix.layer1_prefix_bytes(), restored.layer1_prefix_bytes());
    let last_seq = (original.events.len() - 1) as u64;
    drop(original);

    let child = wb
        .fork_session(&scope, "original", last_seq, "branch")
        .await
        .unwrap();
    let (child_prefix, child_request) = chat_request(&wb, &child, "branch", "turn_2");
    let fresh = wb.open_or_create_session(&scope, "fresh").unwrap();
    let (fresh_prefix, fresh_request) = chat_request(&wb, &fresh, "fresh", "start");
    for body in [&child_request, &fresh_request] {
        assert!(has_tool(body, "mcp__atlas__search") && has_tool(body, "mcp__wiki__search"));
    }
    assert_eq!(
        child_prefix.layer1_prefix_bytes(),
        fresh_prefix.layer1_prefix_bytes()
    );
    assert_ne!(
        fresh_prefix.layer1_prefix_bytes(),
        prefix.layer1_prefix_bytes()
    );
}

#[test]
fn pre_snapshot_diary_keeps_only_core_tools_when_plugins_are_enabled() {
    let dir = tempfile::tempdir().unwrap();
    let paths = FsPaths::from_roots(dir.path().join("app"), dir.path().join("data"));
    let core = Arc::new(AppCore::open(paths.clone()).unwrap());
    configure_servers(&core, &["wiki"]);
    let scope = SessionScope::Global;
    let old = SessionDiary::create(&paths, "legacy", scope.clone(), core.redactor()).unwrap();
    let path = old.path().to_owned();
    drop(old);
    let mut cover: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    cover.as_object_mut().unwrap().remove("mcp_tools");
    let untouched = format!("{}\n", cover);
    fs::write(&path, &untouched).unwrap();
    let wb = AiWorkbench::new(core);
    let resumed = wb.open_or_create_session(&scope, "legacy").unwrap();
    let (_, body) = chat_request(&wb, &resumed, "legacy", "new");
    assert!(has_tool(&body, "instance__list"));
    assert!(!has_tool(&body, "mc__preflight"));
    assert!(!has_tool(&body, "mcp__wiki__search"));
    assert_eq!(fs::read_to_string(resumed.diary.path()).unwrap(), untouched);
}

#[test]
fn v2_prefix_survives_mode_preset_checkpoint_and_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let paths = FsPaths::from_roots(dir.path().join("app"), dir.path().join("data"));
    let wb = AiWorkbench::new(Arc::new(AppCore::open(paths).unwrap()));
    let scope = SessionScope::Global;
    let mut session = wb.open_or_create_session(&scope, "compact-prefix").unwrap();
    enter_turn(&mut session, "old");
    let (before, first) = chat_request(&wb, &session, "compact-prefix", "old");
    let guidance = "Collect measured frame times.";
    session
        .diary
        .append(&DiaryEvent::TurnPresetApplied {
            turn_id: "new".into(),
            id: "builtin.perf".into(),
            template_revision: 1,
            instruction: guidance.into(),
        })
        .unwrap();
    session
        .diary
        .append(&DiaryEvent::UserInput {
            turn_id: "new".into(),
            text: "measure".into(),
            attached_run_id: None,
            mode: Some(crate::HarnessMode::Plan),
            images: vec![],
            created_at: 2,
        })
        .unwrap();
    session.refresh_events().unwrap();
    let event = super::compact_now(wb.core(), &session.events, &scope, 1)
        .unwrap()
        .unwrap();
    session.diary.append(&event).unwrap();
    drop(session);
    let restored = wb.open_session(&scope, "compact-prefix").unwrap();
    let (after, request) = chat_request(&wb, &restored, "compact-prefix", "new");
    assert_eq!(before.layer1_prefix_bytes(), after.layer1_prefix_bytes());
    assert_eq!(first["messages"][0], request["messages"][0]);
    assert_eq!(first["tools"], request["tools"]);
    let messages = request["messages"].as_array().unwrap();
    let matching: Vec<_> = messages
        .iter()
        .filter(|msg| msg.to_string().contains(guidance))
        .collect();
    assert_eq!(matching.len(), 1);
    assert_eq!(matching[0]["role"], "user");
    assert!(matching[0]["content"].to_string().contains("measure"));
}
