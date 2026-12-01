//! Verify redacted history replay and preservation of available artifacts across forks.

use super::*;

#[test]
fn turn_error_event_persists_redacted_and_does_not_pollute_prompt_replay() {
    let (_dir, paths) = paths();
    let redactor = Redactor::with_home("/Users/alice");
    redactor.register("api_key", "sk-secret-key-9999");
    let mut diary =
        SessionDiary::create(&paths, "err_ses", SessionScope::Global, &redactor).unwrap();
    diary.append(&user("t1", "检查模组")).unwrap();
    diary
        .append(&DiaryEvent::TurnError {
            turn_id: "t1".into(),
            code: "NETWORK_ERROR".into(),
            message: "流中断 sk-secret-key-9999 /Users/alice".into(),
            hint: Some("稍后重试 sk-secret-key-9999".into()),
            created_at: 42,
        })
        .unwrap();
    let events = read_session(diary.path()).unwrap();
    let Some(DiaryEvent::TurnError {
        code,
        message,
        hint,
        ..
    }) = events.last()
    else {
        panic!("expected TurnError event");
    };
    assert_eq!(code, "NETWORK_ERROR");
    assert!(!message.contains("sk-secret-key-9999"));
    assert!(!message.contains("/Users/alice"));
    assert!(!hint
        .as_deref()
        .unwrap_or_default()
        .contains("sk-secret-key-9999"));

    let host = crate::prompt::HostSummary {
        os: "macos".into(),
        chip: "aarch64".into(),
        memory_mib: 16384,
    };
    let prompt = crate::prompt::Prompt::new(
        crate::tools::FrozenTools::build_default(),
        &host,
        None,
        None,
        &redactor,
    )
    .unwrap();
    let replayed = prompt
        .messages(
            &events,
            crate::prompt::ResolvedReasoningPolicy::PreserveAcrossTurnsWithTools,
            None,
            &redactor,
        )
        .unwrap();
    assert_eq!(replayed.messages.len(), 3);
    assert_eq!(replayed.messages[2]["role"], "user");
}

#[test]
fn fork_ignores_arbitrary_content_artifact_id_and_skips_evicted_artifacts() {
    use dmc_core::storage::ArtifactStore;

    let (_dir, paths) = paths();
    let redactor = Redactor::with_home("");
    let scope = SessionScope::Global;
    let store = ArtifactStore::new(&paths.data_root);
    let kept = store
        .write_redacted_artifact("src_art", "still present", &redactor)
        .unwrap();
    let evicted = store
        .write_redacted_artifact("src_art", "will be evicted", &redactor)
        .unwrap();

    let mut diary = SessionDiary::create(&paths, "src_art", scope.clone(), &redactor).unwrap();
    diary.append(&user("t1", "read")).unwrap();
    // 1. ToolResult with arbitrary content.artifact_id and artifact_id: None MUST be ignored by fork!
    diary.append(&call("t1", "c0", 0)).unwrap();
    diary
        .append(&DiaryEvent::ToolResult {
            turn_id: "t1".into(),
            call_id: "c0".into(),
            call_index: 0,
            status: ToolResultStatus::Ok,
            synthetic: false,
            content: json!({"artifact_id": "not-a-valid-ulid-from-user-json"}),
            artifact_id: None,
            created_at: 1,
        })
        .unwrap();
    // 2. Real artifact that stays on disk + real artifact that gets evicted before fork.
    diary.append(&call("t1", "c1", 0)).unwrap();
    diary
        .append(&DiaryEvent::ToolResult {
            turn_id: "t1".into(),
            call_id: "c1".into(),
            call_index: 0,
            status: ToolResultStatus::Ok,
            synthetic: false,
            content: json!({"ok": true}),
            artifact_id: Some(kept.artifact_id.clone()),
            created_at: 1,
        })
        .unwrap();
    diary.append(&call("t1", "c2", 0)).unwrap();
    diary
        .append(&DiaryEvent::ToolResult {
            turn_id: "t1".into(),
            call_id: "c2".into(),
            call_index: 0,
            status: ToolResultStatus::Ok,
            synthetic: false,
            content: json!({"ok": true}),
            artifact_id: Some(evicted.artifact_id.clone()),
            created_at: 1,
        })
        .unwrap();
    let src_path = diary.path().to_owned();
    drop(diary);

    // Simulate cache eviction of the second artifact file.
    fs::remove_file(
        paths
            .data_root
            .join("cache/artifacts/src_art")
            .join(format!("{}.txt", evicted.artifact_id)),
    )
    .unwrap();

    let forked = fork_session(&src_path, 7, "dst_art", &paths, &redactor).unwrap();
    drop(forked);
    let page = store
        .read_artifact_page("dst_art", &kept.artifact_id, 0, 1)
        .unwrap();
    assert_eq!(page.lines, vec!["still present"]);
}
