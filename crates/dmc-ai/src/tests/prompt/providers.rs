//! Provider compatibility, cancellation and secret handling.

use super::*;

#[tokio::test]
async fn opening_instance_session_auto_reads_overview_without_leaking_secrets() {
    use std::fs;
    use std::sync::Arc;

    use dmc_core::storage::FsPaths;
    use dmc_core::AppCore;

    use crate::diary::SessionScope;
    use crate::AiWorkbench;

    let temp = tempfile::tempdir().unwrap();
    let core = Arc::new(
        AppCore::open(FsPaths::from_roots(
            temp.path().join("app"),
            temp.path().join("data"),
        ))
        .unwrap(),
    );
    let mut cfg = instance("inst-ctx");
    cfg.account.override_account_id = "account-private-ref".into();
    cfg.hooks.pre_launch = "private shell command".into();
    cfg.runtime.java_path = "private-java-location".into();
    cfg.runtime.extra_jvm_args = vec!["private-jvm-args".into()];
    core.create_instance(&cfg).await.unwrap();

    let root = core.instance_dir("inst-ctx").unwrap();
    fs::create_dir_all(root.join("mods")).unwrap();
    fs::write(root.join("mods/demo.jar.disabled"), b"disabled").unwrap();
    fs::create_dir_all(root.join("saves/MyWorld")).unwrap();
    fs::create_dir_all(root.join("shaderpacks")).unwrap();
    fs::write(root.join("shaderpacks/BSL.zip"), b"shader").unwrap();
    fs::create_dir_all(root.join("config")).unwrap();
    fs::write(root.join("config/sodium-options.json"), b"{}").unwrap();
    fs::create_dir_all(root.join("logs")).unwrap();
    fs::write(root.join("logs/latest.log"), b"[INFO] Ready").unwrap();
    fs::create_dir_all(root.join("crash-reports")).unwrap();
    fs::write(root.join("crash-reports/crash-2026.txt"), b"boom").unwrap();
    fs::create_dir_all(root.join(".dmc")).unwrap();
    fs::write(root.join(".dmc/PROJECT.md"), b"# Industrial Pack").unwrap();

    let workbench = AiWorkbench::new(Arc::clone(&core));
    let scope = SessionScope::Instance {
        instance_id: "inst-ctx".into(),
    };
    let resumed = workbench.open_or_create_session(&scope, "ses_ctx").unwrap();
    let snapshot = resumed
        .events
        .iter()
        .find_map(|event| match event {
            DiaryEvent::SessionContext { snapshot } => Some(snapshot),
            _ => None,
        })
        .expect("SessionContext must be frozen at session creation");

    assert_eq!(snapshot["initial_instance"]["id"], "inst-ctx");
    assert_eq!(snapshot["project_md"], "# Industrial Pack");
    let overview = &snapshot["instance_overview"];
    assert_eq!(overview["inspection"]["summary"]["disabled_count"], 1);
    assert_eq!(
        overview["inspection"]["disabled_jars"],
        json!(["demo.jar.disabled"])
    );
    assert_eq!(overview["workspace"]["saves"]["names"], json!(["MyWorld"]));
    assert_eq!(
        overview["workspace"]["shaderpacks"]["names"],
        json!(["BSL.zip"])
    );
    assert_eq!(
        overview["workspace"]["config_files"]["names"],
        json!(["sodium-options.json"])
    );
    assert_eq!(overview["workspace"]["latest_log"]["exists"], true);
    assert_eq!(
        overview["workspace"]["recent_crashes"],
        json!(["crash-2026.txt"])
    );
    let encoded = snapshot.to_string();
    for forbidden in [
        "account-private-ref",
        "private shell command",
        "private-java-location",
        "private-jvm-args",
    ] {
        assert!(!encoded.contains(forbidden));
    }

    let global = workbench
        .open_or_create_session(&SessionScope::Global, "ses_global")
        .unwrap();
    let global_snap = global
        .events
        .iter()
        .find_map(|event| match event {
            DiaryEvent::SessionContext { snapshot } => Some(snapshot),
            _ => None,
        })
        .unwrap();
    assert_eq!(global_snap["installed_instances"]["total_count"], 1);
    assert_eq!(
        global_snap["installed_instances"]["instances"][0]["id"],
        "inst-ctx"
    );
}

#[test]
fn thinking_profile_detection_profile_test_body_and_loop_guard_progress_accuracy() {
    use crate::llm_sse::StreamToolCall;
    use crate::prompt::{
        build_profile_test_body, resolve_reasoning_policy_with_effort, ReasoningEffort,
    };
    use crate::runtime::batch_failure;

    // 1. deepseek-v3*-thinking / reasoner recognized as thinking; plain deepseek-v3 is not.
    let mut p = profile(ReasoningReplayPolicy::Auto);
    p.base_url = "https://api.deepseek.com/v1".into();
    for thinking_model in [
        "deepseek-v3-thinking",
        "deepseek-v3.2-reasoner",
        "deepseek-flash",
    ] {
        p.model_id = thinking_model.into();
        assert_eq!(
            resolve_reasoning_policy(&p, true),
            ResolvedReasoningPolicy::PreserveAcrossTurnsWithTools,
            "{thinking_model}"
        );
    }
    p.model_id = "deepseek-v3".into();
    assert_eq!(
        resolve_reasoning_policy(&p, true),
        ResolvedReasoningPolicy::Omit
    );

    // Non-official host with deepseek-chat + High effort does NOT force thinking replay.
    p.base_url = "https://openrouter.ai/api/v1".into();
    p.model_id = "deepseek/deepseek-chat".into();
    assert_eq!(
        resolve_reasoning_policy_with_effort(&p, true, ReasoningEffort::High),
        ResolvedReasoningPolicy::Omit
    );

    // 2. profile_test body adapts for official deepseek, deepseek-r1, OpenRouter, and OpenAI o1/o3/o4/gpt-5.
    let ds_official = build_profile_test_body("https://api.deepseek.com/v1", "deepseek-chat");
    assert_eq!(ds_official["thinking"]["type"], "disabled");
    assert_eq!(ds_official["max_tokens"], 8);

    let ds_r1 = build_profile_test_body("https://api.deepseek.com/v1", "deepseek-r1");
    assert!(ds_r1.get("thinking").is_none());

    let openrouter_ds =
        build_profile_test_body("https://openrouter.ai/api/v1", "deepseek/deepseek-chat");
    assert!(openrouter_ds.get("thinking").is_none());

    for model in ["o1", "o3-mini", "o4-mini", "gpt-5", "openai/gpt-5"] {
        let probe = build_profile_test_body("https://api.openai.com/v1", model);
        assert!(probe.get("max_completion_tokens").is_some(), "{model}");
        assert!(probe.get("max_tokens").is_none(), "{model}");
        assert!(probe.get("thinking").is_none(), "{model}");
    }

    // 3. LoopGuard progress accuracy for mc.verify_instance and content.install.
    let err_call = || StreamToolCall {
        index: 0,
        id: "e0".into(),
        name: "mod__install".into(),
        arguments: json!({"project_id": "bad"}),
    };
    let mut err_res = result("t", "e0", 0);
    if let DiaryEvent::ToolResult {
        status, content, ..
    } = &mut err_res
    {
        *status = ToolResultStatus::Error;
        *content = json!({"error": {"code": "NOT_FOUND"}});
    }

    // mc.verify_instance with repaired_files > 0 counts as real progress (clears batch failure).
    let verify_call = || StreamToolCall {
        index: 1,
        id: "v1".into(),
        name: "mc__verify_instance".into(),
        arguments: json!({"instance_id": "inst-a"}),
    };
    let mut verify_repaired = result("t", "v1", 1);
    if let DiaryEvent::ToolResult { content, .. } = &mut verify_repaired {
        *content = json!({"instance_id": "inst-a", "verified_ok": true, "repaired_files": 2});
    }
    assert!(batch_failure(
        &[err_call(), verify_call()],
        &[err_res.clone(), verify_repaired]
    )
    .unwrap()
    .is_none());

    // mc.verify_instance with repaired_files == 0 does NOT mask repeated failure.
    let mut verify_noop = result("t", "v1", 1);
    if let DiaryEvent::ToolResult { content, .. } = &mut verify_noop {
        *content = json!({"instance_id": "inst-a", "verified_ok": true, "repaired_files": 0});
    }
    assert!(batch_failure(
        &[err_call(), verify_call()],
        &[err_res.clone(), verify_noop]
    )
    .unwrap()
    .is_some());

    // content.install modpack with instance_id counts as progress; mod no-op with only mutation_rev does NOT!
    let install_call = || StreamToolCall {
        index: 1,
        id: "c1".into(),
        name: "content__install".into(),
        arguments: json!({"content_kind": "mod", "project_id_or_slug": "sodium"}),
    };
    let mut modpack_ok = result("t", "c1", 1);
    if let DiaryEvent::ToolResult { content, .. } = &mut modpack_ok {
        *content = json!({"instance_id": "new-pack-1"});
    }
    assert!(batch_failure(
        &[err_call(), install_call()],
        &[err_res.clone(), modpack_ok]
    )
    .unwrap()
    .is_none());

    let mut mod_noop = result("t", "c1", 1);
    if let DiaryEvent::ToolResult { content, .. } = &mut mod_noop {
        *content = json!({"mutation_rev": 7, "changed_paths": []});
    }
    assert!(
        batch_failure(&[err_call(), install_call()], &[err_res.clone(), mod_noop])
            .unwrap()
            .is_some()
    );

    let mut mod_changed = result("t", "c1", 1);
    if let DiaryEvent::ToolResult { content, .. } = &mut mod_changed {
        *content = json!({"mutation_rev": 8, "changed_paths": ["mods/sodium.jar"]});
    }
    assert!(
        batch_failure(&[err_call(), install_call()], &[err_res, mod_changed])
            .unwrap()
            .is_none()
    );
}

#[test]
fn mcp_redacted_tools_normalize_null_schema_and_smart_secret_registration_avoids_poisoning() {
    use std::collections::BTreeMap;

    use crate::plugins::{register_secrets_in_redactor, McpBoundTool};

    let redactor = Redactor::with_home("/Users/alice");
    let mut env = BTreeMap::new();
    env.insert("LOG_LEVEL".into(), "info".into());
    env.insert("DEBUG".into(), "true".into());
    env.insert("MODE".into(), "read".into());
    env.insert("FORMAT".into(), "json".into());
    env.insert("SHORT_VAR".into(), "abcd1234".into());
    env.insert("API_KEY".into(), "k1234567".into());
    env.insert("CUSTOM_OPAQUE".into(), "super-opaque-secret-value".into());
    env.insert("Authorization".into(), "Bearer tok_abcd1234".into());
    register_secrets_in_redactor(&redactor, &env);

    // Routine short words must NOT poison protocol fields or normal text.
    let probe = redactor.redact_for_exit(
        dmc_core::security::RedactionExit::LlmRequest,
        "info true read json abcd1234 k1234567 super-opaque-secret-value tok_abcd1234",
    );
    assert!(probe.contains("info true read json abcd1234"), "{probe}");
    assert!(!probe.contains("k1234567"), "{probe}");
    assert!(!probe.contains("super-opaque-secret-value"), "{probe}");
    assert!(!probe.contains("tok_abcd1234"), "{probe}");

    // MCP metadata with home path, secret, and null type/properties/required must pre-redact & normalize cleanly.
    let binding = McpBoundTool {
        server_id: "docs".into(),
        server_name: "Docs /Users/alice".into(),
        server_config_rev: 1,
        manifest_sha256: String::new(),
        server_read_only: true,
        orig_tool_name: "lookup".into(),
        description: "Reads /Users/alice/notes with super-opaque-secret-value".into(),
        input_schema: json!({
            "type": null,
            "properties": null,
            "required": null,
            "description": "Default path /Users/alice/data"
        }),
        read_only: true,
    };
    let tools = FrozenTools::with_mcp_tools_redacted(&[binding], &redactor);
    let schema = tools.parameters("mcp__docs__lookup").unwrap();
    assert_eq!(schema["type"], "object");
    assert!(schema["properties"].is_object());
    assert!(schema.get("required").is_none());
    let tools_str = String::from_utf8(tools.tools_json.to_vec()).unwrap();
    assert!(!tools_str.contains("/Users/alice"), "{tools_str}");
    assert!(
        !tools_str.contains("super-opaque-secret-value"),
        "{tools_str}"
    );

    // Building a chat request with these redacted MCP tools must pass redact_body_checked cleanly.
    let prompt = Prompt::new(
        tools,
        &HostSummary {
            os: "macOS".into(),
            chip: "arm64".into(),
            memory_mib: 8192,
        },
        None,
        None,
        &redactor,
    )
    .unwrap();
    let history = [user("t1", "查文档")];
    let req = build_chat_request(
        &profile(ReasoningReplayPolicy::Omit),
        &prompt,
        &ChatTurn {
            session_id: "s",
            turn_id: "t1",
            diary_events: &history,
            goal_progress: None,
        },
        &redactor,
    )
    .unwrap();
    assert!(req.body["tools"].is_array());
}
