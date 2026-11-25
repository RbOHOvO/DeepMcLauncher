//! 验证相同 JAR 的副本安装保持无改动，并保留同批失败的早停计数。

use super::*;
use crate::compaction::{LoopGuard, LoopStopReason};
use crate::diary::{DiaryEvent, ToolResultStatus};
use crate::llm_sse::StreamToolCall;
use crate::runtime::batch_failure;

#[tokio::test]
async fn identical_clone_mod_install_does_not_reset_early_stop() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let staged = root.join("verified.jar");
    let rel = "mods/test.jar";
    let dest = root.join(rel);
    std::fs::write(&staged, b"mod contents").unwrap();
    let sha = sha256_file_sync(&staged).unwrap();

    let cancel = CancellationToken::new();
    let first = commit_clone_mod(root, rel, &staged, &sha, &cancel)
        .await
        .unwrap();
    assert_eq!(
        first.value,
        json!({"changed": true, "changed_paths": [rel]})
    );
    assert_eq!(std::fs::read(&dest).unwrap(), b"mod contents");
    std::fs::write(&staged, b"mod contents").unwrap();
    let noop = commit_clone_mod(root, rel, &staged, &sha, &cancel)
        .await
        .unwrap();
    assert_eq!(noop.value, json!({"changed": false, "changed_paths": []}));
    assert!(staged.is_file());
    assert_eq!(std::fs::read(&dest).unwrap(), b"mod contents");

    let calls = ["same", "failed"]
        .into_iter()
        .enumerate()
        .map(|(index, id)| StreamToolCall {
            index,
            id: id.into(),
            name: "mod__install".into(),
            arguments: json!({"clone_id": "clone", "project_id": id}),
        })
        .collect::<Vec<_>>();
    let results = [noop.value, json!({"error": {"code": "NOT_FOUND"}})]
        .into_iter()
        .zip(&calls)
        .map(|(content, call)| DiaryEvent::ToolResult {
            turn_id: "turn".into(),
            call_id: call.id.clone(),
            call_index: call.index,
            status: if call.index == 0 {
                ToolResultStatus::Ok
            } else {
                ToolResultStatus::Error
            },
            synthetic: false,
            content,
            artifact_id: None,
            created_at: 0,
        })
        .collect::<Vec<_>>();
    let mut guard = LoopGuard::default();
    for round in 1..=4 {
        assert_eq!(
            guard.record_tool_turn(batch_failure(&calls, &results).unwrap()),
            (round == 4).then_some(LoopStopReason::NoProgressEarlyStop)
        );
    }
}
