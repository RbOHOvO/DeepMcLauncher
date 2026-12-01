//! 真机端到端 AI 压测（默认 `#[ignore]`）：使用本机已配置的活跃模型档案验证完整工具链、推理档位切换、前缀压缩、分叉与副本生命周期，结束后自动清理全部测试会话。

use std::sync::Arc;

use dmc_ai::diary::{DiaryEvent, SessionScope};
use dmc_ai::DesktopBridge;
use dmc_core::storage::FsPaths;
use dmc_core::{AppCore, CallRequest};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;
use ulid::Ulid;

const SKYBLOCK_ID: &str = "mc_df6b8ba2-85db-432d-9a84-f0fe9fb8f944";

async fn call(bridge: &DesktopBridge, command: &str, params: Value) -> Result<Value, String> {
    bridge
        .invoke_desktop(
            CallRequest {
                command: command.to_owned(),
                params,
                confirm_token: None,
            },
            CancellationToken::new(),
        )
        .await
        .map_err(|e| format!("[{}] {} (hint={:?})", e.code.as_str(), e.message, e.hint))
}

async fn open_fresh_session(bridge: &DesktopBridge, scope: &SessionScope) -> String {
    let id = format!("ses_{}", Ulid::new());
    call(
        bridge,
        "ai.session_open",
        json!({ "scope": scope, "session_id": id }),
    )
    .await
    .expect("open fresh session");
    id
}

async fn cleanup_session(bridge: &DesktopBridge, scope: &SessionScope, session_id: &str) {
    let _ = call(
        bridge,
        "ai.session_delete",
        json!({ "scope": scope, "session_id": session_id }),
    )
    .await;
}

fn summarize_turn_events(events: &[DiaryEvent]) -> String {
    let mut tools = Vec::new();
    let mut errors = Vec::new();
    let mut prompt_toks = 0u64;
    let mut hit_toks = 0u64;
    for ev in events {
        match ev {
            DiaryEvent::ToolCall { tool_name, .. } => tools.push(tool_name.clone()),
            DiaryEvent::ToolResult {
                status,
                artifact_id,
                ..
            } => {
                if let Some(last) = tools.last_mut() {
                    let art = artifact_id.as_deref().map(|_| "+art").unwrap_or("");
                    last.push_str(&format!("({status:?}{art})"));
                }
            }
            DiaryEvent::AssistantText { usage: Some(u), .. } => {
                prompt_toks += u.prompt_tokens;
                hit_toks += u.prompt_cache_hit_tokens.or(u.cached_tokens).unwrap_or(0);
            }
            DiaryEvent::TurnError { code, message, .. } => {
                errors.push(format!("{code}: {message}"));
            }
            _ => {}
        }
    }
    let cache_pct = (hit_toks * 100).checked_div(prompt_toks).unwrap_or(0);
    format!(
        "tools=[{}] prompt_tok={} cache={}% turn_errors={:?}",
        tools.join(", "),
        prompt_toks,
        cache_pct,
        errors
    )
}

#[tokio::test]
#[ignore = "calls live DeepSeek API & real local AppCore; run explicitly with --ignored --nocapture"]
async fn live_e2e_ai_deep_stress_suite() {
    let paths = FsPaths::detect().expect("detect paths");
    let core = Arc::new(AppCore::open(paths).expect("open AppCore"));
    let bridge = DesktopBridge::new(Arc::clone(&core));

    let profiles = call(&bridge, "ai.profile_list", json!({}))
        .await
        .expect("profile_list");
    let active_id = profiles["profiles"]
        .as_array()
        .and_then(|arr| arr.iter().find(|p| p["is_active"] == true).or(arr.first()))
        .and_then(|p| p["id"].as_str())
        .expect("active AI profile required")
        .to_owned();
    eprintln!("=== Active profile: {active_id} ===");

    // 1. Profile connectivity probe
    let probe = call(&bridge, "ai.profile_test", json!({ "id": active_id }))
        .await
        .expect("profile_test");
    eprintln!("[T0 profile_test] {probe}");
    assert_eq!(probe["ok"], true, "profile_test failed: {probe}");

    let mut created_sessions: Vec<(SessionScope, String)> = Vec::new();
    let skyblock_scope = SessionScope::Instance {
        instance_id: SKYBLOCK_ID.to_owned(),
    };
    let global_scope = SessionScope::Global;

    let suite_result: Result<(), String> = async {
        // 2. Scenario A: Original failing Skyblock mod inspection + multi-turn effort switching (Auto -> Off -> High) + CurseForge slug + /compact + post-compact turn
        let ses_a = open_fresh_session(&bridge, &skyblock_scope).await;
        created_sessions.push((skyblock_scope.clone(), ses_a.clone()));

        eprintln!("\n--- [T1] Skyblock inspection (effort=auto) ---");
        let r1 = call(
            &bridge,
            "ai.send_message",
            json!({
                "scope": skyblock_scope,
                "session_id": ses_a,
                "text": "检查当前版本的模组依赖、前置缺失和冲突，直接给结论。",
                "profile_id": active_id,
                "mode": "default",
                "effort": "auto"
            }),
        )
        .await?;
        eprintln!(
            "[T1 status={}] reply_len={} preview={:?}",
            r1["status"]["kind"],
            r1["text"].as_str().unwrap_or("").chars().count(),
            r1["text"]
                .as_str()
                .unwrap_or("")
                .chars()
                .take(140)
                .collect::<String>()
        );
        assert_eq!(r1["status"]["kind"], "completed", "T1 not completed: {r1}");

        eprintln!("\n--- [T2] Effort=Off follow-up ---");
        let r2 = call(
            &bridge,
            "ai.send_message",
            json!({
                "scope": skyblock_scope,
                "session_id": ses_a,
                "text": "用一句话说明当前版本里有哪些渲染优化或光影模组。",
                "profile_id": active_id,
                "mode": "default",
                "effort": "off"
            }),
        )
        .await?;
        eprintln!(
            "[T2 status={}] preview={:?}",
            r2["status"]["kind"],
            r2["text"]
                .as_str()
                .unwrap_or("")
                .chars()
                .take(120)
                .collect::<String>()
        );
        assert_eq!(r2["status"]["kind"], "completed", "T2 not completed: {r2}");

        eprintln!("\n--- [T3] Effort=High + CurseForge slug content.list_versions ---");
        let r3 = call(
            &bridge,
            "ai.send_message",
            json!({
                "scope": skyblock_scope,
                "session_id": ses_a,
                "text": "调用 content.list_versions，参数传 source=\"curseforge\"、id_or_slug=\"ends-delight\"、loaders=[\"forge\"]、game_versions=[\"1.20.1\"]，告诉我返回的最新版本号即可。",
                "profile_id": active_id,
                "mode": "default",
                "effort": "high"
            }),
        )
        .await?;
        eprintln!(
            "[T3 status={}] preview={:?}",
            r3["status"]["kind"],
            r3["text"]
                .as_str()
                .unwrap_or("")
                .chars()
                .take(140)
                .collect::<String>()
        );
        assert_eq!(r3["status"]["kind"], "completed", "T3 not completed: {r3}");

        let opened_a = call(
            &bridge,
            "ai.session_open",
            json!({ "scope": skyblock_scope, "session_id": ses_a }),
        )
        .await?;
        let events_a: Vec<DiaryEvent> =
            serde_json::from_value(opened_a["events"].clone()).map_err(|e| e.to_string())?;
        eprintln!("[T1-T3 telemetry] {}", summarize_turn_events(&events_a));

        // 3. Scenario B: Manual /compact (prefix-replay compaction) + post-compaction Turn 4
        eprintln!("\n--- [T4] Manual /compact + post-compact turn ---");
        let compacted = call(
            &bridge,
            "ai.session_compact",
            json!({
                "scope": skyblock_scope,
                "session_id": ses_a,
                "keep_recent_turns": 1
            }),
        )
        .await?;
        eprintln!("[T4 compact] {compacted}");
        assert_eq!(compacted["compacted"], true, "compaction failed: {compacted}");

        let r4 = call(
            &bridge,
            "ai.send_message",
            json!({
                "scope": skyblock_scope,
                "session_id": ses_a,
                "text": "回顾一下我们刚确认的 ends-delight 在 1.20.1 的版本结论，一句话回答。",
                "profile_id": active_id,
                "mode": "default",
                "effort": "auto"
            }),
        )
        .await?;
        eprintln!(
            "[T4 post-compact status={}] preview={:?}",
            r4["status"]["kind"],
            r4["text"]
                .as_str()
                .unwrap_or("")
                .chars()
                .take(120)
                .collect::<String>()
        );
        assert_eq!(r4["status"]["kind"], "completed", "T4 not completed: {r4}");

        // 4. Scenario C: Fork session + continue after fork
        eprintln!("\n--- [T5] Session fork + follow-up ---");
        let forked = call(
            &bridge,
            "ai.session_fork",
            json!({
                "scope": skyblock_scope,
                "source_session_id": ses_a,
                "from_seq": (events_a.len() - 1) as u64
            }),
        )
        .await?;
        let fork_id = forked["session_id"]
            .as_str()
            .ok_or("missing forked session_id")?
            .to_owned();
        created_sessions.push((skyblock_scope.clone(), fork_id.clone()));
        eprintln!("[T5 forked] new_id={fork_id}");

        // 5. Scenario D: Chinese community modpack search in Global Plan mode (content.search + content.search_mcmod)
        eprintln!("\n--- [T6] Global Plan mode Chinese modpack search ---");
        let ses_b = open_fresh_session(&bridge, &global_scope).await;
        created_sessions.push((global_scope.clone(), ses_b.clone()));
        let r6 = call(
            &bridge,
            "ai.send_message",
            json!({
                "scope": global_scope,
                "session_id": ses_b,
                "text": "帮我查一下「末日灾变」整合包在公开市场和 BBSMC 的真实来源，不要安装，直接给结论。",
                "profile_id": active_id,
                "mode": "plan",
                "effort": "low"
            }),
        )
        .await?;
        eprintln!(
            "[T6 status={}] preview={:?}",
            r6["status"]["kind"],
            r6["text"]
                .as_str()
                .unwrap_or("")
                .chars()
                .take(160)
                .collect::<String>()
        );
        assert_eq!(r6["status"]["kind"], "completed", "T6 not completed: {r6}");
        let opened_b = call(
            &bridge,
            "ai.session_open",
            json!({ "scope": global_scope, "session_id": ses_b }),
        )
        .await?;
        let events_b: Vec<DiaryEvent> =
            serde_json::from_value(opened_b["events"].clone()).map_err(|e| e.to_string())?;
        eprintln!("[T6 telemetry] {}", summarize_turn_events(&events_b));

        // 6. Scenario E: Isolated clone lifecycle (clone -> jar.inspect(clone_id) -> crash.analyze(clone_id, no run_id) -> discard_clone)
        eprintln!("\n--- [T7] Isolated clone lifecycle + crash.analyze without run_id ---");
        let ses_c = open_fresh_session(&bridge, &skyblock_scope).await;
        created_sessions.push((skyblock_scope.clone(), ses_c.clone()));
        let r7 = call(
            &bridge,
            "ai.send_message",
            json!({
                "scope": skyblock_scope,
                "session_id": ses_c,
                "text": "请依次完成这三步：1) 调用 instance.clone 为当前版本建一个隔离副本；2) 在该副本上并行调用 jar.inspect 和 crash.analyze（只传 clone_id，不传 run_id）；3) 调用 instance.discard_clone 删除该副本。全部完成后用一句话汇报结果。",
                "profile_id": active_id,
                "mode": "default",
                "effort": "low"
            }),
        )
        .await?;
        eprintln!(
            "[T7 status={}] preview={:?}",
            r7["status"]["kind"],
            r7["text"]
                .as_str()
                .unwrap_or("")
                .chars()
                .take(160)
                .collect::<String>()
        );
        assert_eq!(r7["status"]["kind"], "completed", "T7 not completed: {r7}");
        let opened_c = call(
            &bridge,
            "ai.session_open",
            json!({ "scope": skyblock_scope, "session_id": ses_c }),
        )
        .await?;
        let events_c: Vec<DiaryEvent> =
            serde_json::from_value(opened_c["events"].clone()).map_err(|e| e.to_string())?;
        eprintln!("[T7 telemetry] {}", summarize_turn_events(&events_c));

        Ok(())
    }
    .await;

    // Cleanup all temporary sessions even if an assertion failed
    for (scope, sid) in &created_sessions {
        cleanup_session(&bridge, scope, sid).await;
    }

    if let Err(err) = suite_result {
        panic!("Live E2E AI stress suite failed: {err}");
    }
}
