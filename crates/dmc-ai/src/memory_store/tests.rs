//! Exercise memory edits at the desktop command and journaled scheduler boundaries.

use std::{fs, path::PathBuf, sync::Arc};

use dmc_core::storage::{compute_toml_fingerprint, FsPaths};
use dmc_core::{AppCore, CallRequest, DmcResult, ErrorCode};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

use crate::desktop_bridge::DesktopBridge;
use crate::diary::{DiaryEvent, SessionScope};
use crate::llm_sse::StreamToolCall;
use crate::scheduler::{ToolBatch, ToolBatchScheduler};
use crate::tools::{encode_tool_name, FrozenTools};
use crate::undo::{TurnSnapshotRef, TurnUndoTracker};

const ID: &str = "test_notes";

struct Fixture {
    bridge: DesktopBridge,
    path: PathBuf,
    _temp: TempDir,
}

impl Fixture {
    async fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let core = Arc::new(
            AppCore::open(FsPaths::from_roots(
                temp.path().join("app"),
                temp.path().join("data"),
            ))
            .unwrap(),
        );
        core.create_instance(&crate::tests::instance(ID))
            .await
            .unwrap();
        let path = core
            .instance_dir(ID)
            .unwrap()
            .join(super::INSTANCE_NOTES_REL);
        Self {
            bridge: DesktopBridge::new(core),
            path,
            _temp: temp,
        }
    }

    async fn call(&self, command: &str, params: Value) -> DmcResult<Value> {
        self.bridge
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

    async fn get(&self) -> Value {
        self.call("ai.memory_get", json!({"instance_id":ID}))
            .await
            .unwrap()
    }

    async fn save_tool(&self, mode: &str) -> (Value, Option<TurnSnapshotRef>) {
        let scheduler =
            ToolBatchScheduler::new(self.bridge.core.clone(), FrozenTools::build_default());
        let mut session = self
            .bridge
            .workbench()
            .open_or_create_session(
                &SessionScope::Instance {
                    instance_id: ID.into(),
                },
                "notes_session",
            )
            .unwrap();
        let calls = [StreamToolCall {
            id: "notes_call".into(),
            index: 0,
            name: encode_tool_name("memory.save"),
            arguments: json!({"scope":"instance","instance_id":ID,"mode":mode,"content":"Updated note"}),
        }];
        let mut tracker = TurnUndoTracker::new("notes_turn");
        let batch = scheduler
            .run_batch(
                ToolBatch {
                    session_id: "notes_session",
                    turn_id: "notes_turn",
                    calls: &calls,
                },
                &mut session.diary,
                &mut tracker,
                CancellationToken::new(),
            )
            .await
            .unwrap();
        let DiaryEvent::ToolResult { content, .. } = &batch.results[0] else {
            panic!("expected memory result")
        };
        session.refresh_events().unwrap();
        let anchor = session.events.into_iter().find_map(|e| match e {
            DiaryEvent::TurnSnapshotRef(a) => Some(a),
            _ => None,
        });
        (content.clone(), anchor)
    }
}

#[tokio::test]
async fn active_run_blocks_scheduler_and_desktop_memory_writes() {
    let f = Fixture::new().await;
    let core = &f.bridge.core;
    core.db()
        .unwrap()
        .insert_run_starting("notes_run", ID, None)
        .unwrap();
    let (result, anchor) = f.save_tool("replace").await;
    assert_eq!(
        result["error"]["code"],
        json!(ErrorCode::InstanceBusy),
        "{result}"
    );
    assert!(anchor.is_none());
    let failed = f.call("ai.memory_set", json!({"scope":"instance","instance_id":ID,"content":"Updated note","expected_absent":true})).await.unwrap_err();
    assert_eq!(failed.code, ErrorCode::InstanceBusy);
    assert_eq!(core.load_instance(ID).unwrap().mutation_rev, 0);
    assert!(!f.path.exists());
}

#[tokio::test]
async fn memory_save_journals_real_receipt_and_undo_restores_original_bytes() {
    let f = Fixture::new().await;
    fs::write(&f.path, "    original  \n\n").unwrap();
    let (result, anchor) = f.save_tool("append").await;
    assert_eq!(result["saved"], true, "{result}");
    let mut anchor = anchor.unwrap();
    assert_eq!((anchor.base_rev, anchor.last_rev), (0, 1));
    let core = &f.bridge.core;
    assert_eq!(
        core.load_instance(ID).unwrap().mutation_rev,
        anchor.last_rev
    );
    assert_eq!(
        core.snapshot_entry_fingerprint(ID, &anchor.snapshot_id, super::INSTANCE_NOTES_REL)
            .await
            .unwrap(),
        Some(compute_toml_fingerprint(b"    original  \n\n"))
    );
    assert_eq!(
        anchor.target_fingerprints[super::INSTANCE_NOTES_REL],
        Some(compute_toml_fingerprint(
            b"    original  \n\nUpdated note\n"
        ))
    );
    assert!(!anchor.interrupted_by_external_write);
    f.bridge.workbench().undo_turn(&mut anchor).await.unwrap();
    assert_eq!(fs::read(&f.path).unwrap(), b"    original  \n\n");
}

#[tokio::test]
async fn previews_have_full_hash_length_and_redaction_flags() {
    let f = Fixture::new().await;
    let raw = vec![b'x'; 40 * 1024];
    fs::write(&f.path, &raw).unwrap();
    let mut global = vec![b'y'; 18 * 1024];
    global.extend_from_slice(b"\nprivate-note-token\n");
    f.bridge
        .core
        .redactor()
        .register("test", "private-note-token");
    fs::write(
        f.bridge.core.paths().unwrap().app_dir.join("ai_memory.md"),
        &global,
    )
    .unwrap();
    let preview = f.get().await;
    assert_eq!(preview["instance_total_bytes"], 40960);
    assert_eq!(preview["instance_bytes"], super::INSTANCE_NOTES_MAX_BYTES);
    assert_eq!(preview["instance_truncated"], true);
    assert_eq!(preview["instance_sha256"], compute_toml_fingerprint(&raw));
    assert_eq!(preview["global_bytes"], super::GLOBAL_MEMORY_MAX_BYTES);
    assert_eq!(preview["global_total_bytes"], global.len());
    assert_eq!(preview["global_sha256"], compute_toml_fingerprint(&global));
    assert_eq!(preview["global_truncated"], true);
    assert_eq!(preview["global_contains_redactions"], true);

    let (result, _) = f.save_tool("append").await;
    assert_eq!(result["error"]["code"], json!(ErrorCode::CloneBaseConflict));
    assert_eq!(fs::read(&f.path).unwrap(), raw);
    let marked = [raw.as_slice(), b"<USER_HOME>"].concat();
    fs::write(&f.path, &marked).unwrap();
    assert_eq!(f.get().await["instance_contains_redactions"], true);
    fs::write(&f.path, "already masked <USER_HOME>").unwrap();
    assert_eq!(f.get().await["instance_contains_redactions"], true);
    let (result, _) = f.save_tool("replace").await;
    assert_eq!(result["error"]["code"], json!(ErrorCode::CloneBaseConflict));
    assert_eq!(
        fs::read_to_string(&f.path).unwrap(),
        "already masked <USER_HOME>"
    );
}

#[tokio::test]
async fn stale_digest_or_unmatched_absence_never_overwrites_notes() {
    let f = Fixture::new().await;
    let mut params =
        json!({"scope":"instance","instance_id":ID,"content":"First","expected_absent":true});
    let receipt = f.call("ai.memory_set", params.clone()).await.unwrap();
    assert_eq!(
        (
            receipt["before_rev"].as_u64(),
            receipt["after_rev"].as_u64()
        ),
        (Some(0), Some(1))
    );
    assert!(receipt["snapshot_id"].is_string());
    assert_eq!(receipt["sha256"], compute_toml_fingerprint(b"First\n"));
    assert_eq!(
        f.call("ai.memory_set", params.clone())
            .await
            .unwrap_err()
            .code,
        ErrorCode::CloneBaseConflict
    );
    params.as_object_mut().unwrap().remove("expected_absent");
    params["expected_sha256"] = receipt["sha256"].clone();
    fs::write(&f.path, "<USER_HOME> external edit").unwrap();
    let err = f.call("ai.memory_set", params.clone()).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::CloneBaseConflict);
    params.as_object_mut().unwrap().remove("expected_sha256");
    assert_eq!(
        f.call("ai.memory_set", params.clone())
            .await
            .unwrap_err()
            .code,
        ErrorCode::CloneBaseConflict
    );
    assert_eq!(
        fs::read_to_string(&f.path).unwrap(),
        "<USER_HOME> external edit"
    );
    params["expected_sha256"] = f.get().await["instance_sha256"].clone();
    params["content"] = json!("");
    let deleted = f.call("ai.memory_set", params).await.unwrap();
    assert_eq!(deleted["after_rev"], 2);
    assert!(deleted["sha256"].is_null());
    assert!(!f.path.exists());
}

#[tokio::test]
async fn global_digest_serializes_concurrent_creates_and_edits() {
    let f = Fixture::new().await;
    let request = json!({"scope":"global","content":"initial","expected_absent":true});
    let (a, b) = tokio::join!(
        f.call("ai.memory_set", request.clone()),
        f.call("ai.memory_set", request)
    );
    let (first, denied) = if a.is_ok() { (a, b) } else { (b, a) };
    let sha = first.unwrap()["sha256"].clone();
    assert_eq!(denied.unwrap_err().code, ErrorCode::CloneBaseConflict);
    let request = |value| json!({"scope":"global","content":value,"expected_sha256":sha});
    let (a, b) = tokio::join!(
        f.call("ai.memory_set", request("one")),
        f.call("ai.memory_set", request("two"))
    );
    let expected = if a.is_ok() {
        assert_eq!(b.unwrap_err().code, ErrorCode::CloneBaseConflict);
        "one\n"
    } else {
        assert_eq!(a.unwrap_err().code, ErrorCode::CloneBaseConflict);
        b.unwrap();
        "two\n"
    };
    let got = f.get().await;
    assert_eq!(got["global_memory"], expected);
    assert_eq!(
        got["global_sha256"],
        compute_toml_fingerprint(expected.as_bytes())
    );
}

#[tokio::test]
async fn global_update_detects_outside_edit_during_merge() {
    let f = Fixture::new().await;
    let core = &f.bridge.core;
    let path = core.paths().unwrap().app_dir.join("ai_memory.md");
    fs::write(&path, "before").unwrap();
    let written = super::update_global_memory(core, |before| {
        assert_eq!(before.content, "before");
        fs::write(&path, "player edit")?;
        Ok("after".into())
    });
    assert_eq!(written.err().unwrap().code, ErrorCode::CloneBaseConflict);
    assert_eq!(fs::read_to_string(path).unwrap(), "player edit");
}

#[tokio::test]
async fn duplicate_memory_append_preserves_exact_bytes_and_revision() {
    let f = Fixture::new().await;
    let raw = b"    existing indentation\r\n\r\nUpdated note   ";
    fs::write(&f.path, raw).unwrap();
    let (result, anchor) = f.save_tool("append").await;
    assert_eq!(result["saved"], true, "{result}");
    assert!(anchor.is_none());
    assert_eq!(fs::read(&f.path).unwrap(), raw);
    assert_eq!(f.bridge.core.load_instance(ID).unwrap().mutation_rev, 0);
}

#[tokio::test]
async fn oversized_short_line_note_finds_existing_marker_past_core_edit_budget() {
    let f = Fixture::new().await;
    let mut raw = vec![b'x'; dmc_core::storage::WORKSPACE_MAX_TEXT_BYTES as usize + 4096];
    for line in raw.chunks_mut(1024) {
        *line.last_mut().unwrap() = b'\n';
    }
    fs::write(&f.path, &raw).unwrap();
    assert_eq!(f.get().await["instance_contains_redactions"], false);
    raw.extend_from_slice(b"<USER_HOME>/pack\n");
    fs::write(&f.path, &raw).unwrap();
    let preview = f.get().await;
    assert_eq!(preview["instance_contains_redactions"], true);
    assert_eq!(preview["instance_sha256"], compute_toml_fingerprint(&raw));
    assert_eq!(preview["instance_total_bytes"], raw.len());
    assert_eq!(preview["instance_truncated"], true);
    assert_eq!(preview["instance_bytes"], super::INSTANCE_NOTES_MAX_BYTES);
}

#[tokio::test]
async fn frozen_project_notes_scrub_whole_secret_before_clipping_preview() {
    let f = Fixture::new().await;
    const SECRET: &str = "visible-to-model-before-fix-private-suffix";
    f.bridge.core.redactor().register("test", SECRET);
    let start = super::INSTANCE_NOTES_MAX_BYTES - 20;
    fs::write(&f.path, format!("{}{SECRET} tail", "a".repeat(start))).unwrap();
    let session = f
        .bridge
        .workbench()
        .open_or_create_session(
            &SessionScope::Instance {
                instance_id: ID.into(),
            },
            "note_freeze",
        )
        .unwrap();
    let project = session
        .events
        .iter()
        .find_map(|e| match e {
            DiaryEvent::SessionContext { snapshot } => snapshot["project_md"].as_str(),
            _ => None,
        })
        .unwrap();
    assert!(project.len() <= super::INSTANCE_NOTES_MAX_BYTES);
    assert!(project[start..].starts_with("<REDACTED:test>"));
    assert!(!project.contains("visible-to-model"));
}

#[cfg(unix)]
#[tokio::test]
async fn frozen_project_notes_reject_linked_note_and_parent() {
    let f = Fixture::new().await;
    let external = f._temp.path().join("external");
    fs::create_dir(&external).unwrap();
    let outside = external.join("PROJECT.md");
    fs::write(&outside, "outside").unwrap();
    std::os::unix::fs::symlink(&outside, &f.path).unwrap();
    assert_eq!(
        super::read_project_stream(&f.bridge.core, ID)
            .unwrap_err()
            .code,
        ErrorCode::SandboxViolation
    );
    let dot_dmc = f.path.parent().unwrap();
    fs::rename(dot_dmc, dot_dmc.with_file_name("original-dmc")).unwrap();
    std::os::unix::fs::symlink(&external, dot_dmc).unwrap();
    assert_eq!(
        super::read_project_stream(&f.bridge.core, ID)
            .unwrap_err()
            .code,
        ErrorCode::SandboxViolation
    );
}

#[tokio::test]
async fn simultaneous_global_appends_from_independent_sessions_keep_every_line() {
    let fixture = Fixture::new().await;
    let core = &fixture.bridge.core;
    let futures = (0..12).map(|i| async move {
        let sid = format!("append_{i}");
        let mut diary = crate::diary::SessionDiary::create(core.paths().unwrap(), &sid, SessionScope::Global, core.redactor()).unwrap();
        let scheduler = ToolBatchScheduler::new(core.clone(), FrozenTools::build_default());
        let calls = [StreamToolCall {
            index: 0, id: "append".into(), name: encode_tool_name("memory.save"),
            arguments: json!({"scope":"global","mode":"append","content":format!("entry-{i}")}),
        }];
        let outcome = scheduler.run_batch(ToolBatch{session_id:&sid, turn_id:"turn", calls:&calls}, &mut diary, &mut TurnUndoTracker::new("turn"), CancellationToken::new()).await.unwrap();
        assert!(matches!(&outcome.results[0], DiaryEvent::ToolResult { content, .. } if content["saved"] == true));
    });
    futures_util::future::join_all(futures).await;
    let saved = fixture.get().await;
    let lines: std::collections::BTreeSet<_> = saved["global_memory"]
        .as_str()
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(lines, (0..12).map(|i| format!("entry-{i}")).collect());
}
