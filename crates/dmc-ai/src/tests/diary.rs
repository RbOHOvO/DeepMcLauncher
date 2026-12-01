//! 验证全部日记事件、五出口向量、补账与分叉。

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{Seek, SeekFrom, Write};

use dmc_core::security::Redactor;
use dmc_core::storage::FsPaths;
use serde_json::{json, Value};

use super::{call, card, reasoning, reply, user};
use crate::diary::{
    session_path, DiaryEvent, FeedbackDecision, ForkOrigin, SessionDiary, SessionScope,
    ToolResultStatus,
};
use crate::diary_resume::{fork_session, read_session, resume_session};
use crate::undo::TurnSnapshotRefRecord;

fn paths() -> (tempfile::TempDir, FsPaths) {
    let dir = tempfile::tempdir().unwrap();
    let paths = FsPaths::from_roots(dir.path().join("app"), dir.path().join("data"));
    paths.ensure_app_dirs().unwrap();
    paths.ensure_data_dirs().unwrap();
    (dir, paths)
}

#[test]
fn diary_persists_all_ten_event_types_and_redacts_tv_01_through_04() {
    let (_dir, paths) = paths();
    let redactor = Redactor::with_home(r"C:\Users\张三");
    redactor.register_batch(&[("secret", "sk-abc123"), ("secret", "sk-abc123XYZ999")]);
    let secret = "key=sk-abc123XYZ999";
    let jwt = "--accessToken eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.sig_part_12345";
    let proxy = "proxy=http://user:p@ss@proxy:8080 Authorization: Bearer tok_98765";
    let home =
        r#"C:\Users\张三\mods {"p":"C:\\Users\\张三"} file:///C:/Users/%E5%BC%A0%E4%B8%89/a"#;
    let mut summary = card();
    summary.next_plan = proxy.into();
    let mut diary = SessionDiary::create(&paths, "s", SessionScope::Global, &redactor).unwrap();
    let events = [
        user("turn", secret),
        reasoning("turn", jwt, false),
        reply("turn", proxy),
        DiaryEvent::ToolCall {
            turn_id: "turn".into(),
            call_id: "call".into(),
            call_index: 0,
            tool_name: "workspace.read".into(),
            arguments: json!({home: [secret]}),
            created_at: 1,
        },
        DiaryEvent::ToolResult {
            turn_id: "turn".into(),
            call_id: "call".into(),
            call_index: 0,
            status: ToolResultStatus::Ok,
            synthetic: false,
            content: json!({"nested": [home]}),
            artifact_id: None,
            created_at: 1,
        },
        DiaryEvent::FeedbackRequested {
            request_id: "card".into(),
            turn_id: "turn".into(),
            card_kind: "diff".into(),
            payload: json!([proxy]),
            created_at: 1,
        },
        DiaryEvent::FeedbackResolved {
            request_id: "card".into(),
            turn_id: "turn".into(),
            decision: FeedbackDecision::Approved,
            selected_items: Some(vec![secret.into()]),
            created_at: 1,
        },
        DiaryEvent::TurnSnapshotRef(TurnSnapshotRefRecord {
            turn_id: "turn".into(),
            snapshot_id: "snap-a".into(),
            instance_id: "instance-a".into(),
            base_rev: 1,
            last_rev: 2,
            interrupted_by_external_write: false,
            undone: false,
            target_fingerprints: BTreeMap::from([(secret.into(), None)]),
        }),
        DiaryEvent::Compaction {
            summary_card: summary,
            compacted_through_seq: 0,
            created_at: 1,
        },
    ];
    for (i, event) in events.iter().enumerate() {
        assert_eq!(diary.append(event).unwrap(), (i + 1) as u64);
    }
    let raw = fs::read_to_string(diary.path()).unwrap();
    let parsed: Vec<Value> = raw
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let kinds: Vec<_> = parsed
        .iter()
        .map(|event| event["type"].as_str().unwrap())
        .collect();
    assert_eq!(
        kinds,
        [
            "session_meta",
            "user_input",
            "assistant_reasoning",
            "assistant_text",
            "tool_call",
            "tool_result",
            "feedback_requested",
            "feedback_resolved",
            "turn_snapshot_ref",
            "compaction",
        ]
    );
    assert_eq!(parsed[1]["text"], "key=<REDACTED:secret>");
    assert_eq!(
        parsed[2]["reasoning_content"],
        "--accessToken <REDACTED:mc_token>"
    );
    assert_eq!(parsed[2]["redacted"], true);
    assert_eq!(
        parsed[3]["text"],
        "proxy=http://<REDACTED:proxy_auth>@proxy:8080 Authorization: Bearer <REDACTED:token>"
    );
    assert_eq!(
        parsed[5]["content"]["nested"][0],
        r#"<USER_HOME>\mods {"p":"<USER_HOME>"} file:///<USER_HOME>/a"#
    );
    assert_eq!(parsed[5]["status"], "OK");
    assert_eq!(parsed[7]["decision"], "approved");
    assert!(parsed[8]["target_fingerprints"]
        .get("key=<REDACTED:secret>")
        .is_some());
    for forbidden in [
        "XYZ999",
        "sig_part_12345",
        "p@ss",
        "tok_98765",
        "张三",
        "%E5%BC%A0",
    ] {
        assert!(!raw.contains(forbidden), "{forbidden}");
    }
    assert_eq!(read_session(diary.path()).unwrap().len(), 10);
}

#[test]
fn resume_closes_cards_and_calls_after_checkpoint_and_preserves_torn_bytes() {
    let (_dir, paths) = paths();
    let redactor = Redactor::with_home("");
    let mut diary = SessionDiary::create(&paths, "s", SessionScope::Global, &redactor).unwrap();
    let file = diary.path().to_owned();
    diary.append(&user("old", "first")).unwrap();
    diary.append(&user("kept", "second")).unwrap();
    diary
        .append(&DiaryEvent::Compaction {
            summary_card: card(),
            compacted_through_seq: 1,
            created_at: 1,
        })
        .unwrap();
    diary.append(&user("a", "continue")).unwrap();
    diary.append(&call("a", "z", 0)).unwrap();
    diary.append(&call("a", "a", 1)).unwrap();
    diary.append(&call("a", "m", 2)).unwrap();
    for id in ["z-card", "a-card"] {
        diary
            .append(&DiaryEvent::FeedbackRequested {
                request_id: id.into(),
                turn_id: "a".into(),
                card_kind: "diff".into(),
                payload: json!({}),
                created_at: 1,
            })
            .unwrap();
    }
    diary.append(&super::result("a", "z", 0)).unwrap();
    assert!(resume_session(&file, &redactor).is_err());
    drop(diary);
    OpenOptions::new()
        .append(true)
        .open(&file)
        .unwrap()
        .write_all(b"{\"type\":")
        .unwrap();
    let raw_before = fs::read(&file).unwrap();
    assert_eq!(read_session(&file).unwrap().len(), 11);
    let resumed = resume_session(&file, &redactor).unwrap();
    assert_eq!(resumed.compaction_index, Some(3));
    assert_eq!(resumed.active_events().len(), 11);
    let synthesized = &resumed.events[11..];
    for (event, id) in synthesized[..2].iter().zip(["z-card", "a-card"]) {
        assert!(
            matches!(event, DiaryEvent::FeedbackResolved { request_id, decision: FeedbackDecision::Interrupted, .. } if request_id == id)
        );
    }
    for (event, (id, index)) in synthesized[2..].iter().zip([("a", 1), ("m", 2)]) {
        assert!(matches!(event, DiaryEvent::ToolResult {
            call_id, call_index, status: ToolResultStatus::Interrupted, synthetic: true, content, ..
        } if call_id == id && *call_index == index && content["error"]["code"] == "INTERRUPTED"));
    }
    assert!(fs::read(&file).unwrap().starts_with(&raw_before));
    drop(resumed);
    let final_bytes = fs::read(&file).unwrap();
    assert_eq!(resume_session(&file, &redactor).unwrap().events.len(), 15);
    assert_eq!(fs::read(&file).unwrap(), final_bytes);
}

#[test]
fn fork_copies_inclusive_prefix_and_leaves_source_untouched() {
    let (_dir, paths) = paths();
    let redactor = Redactor::with_home("");
    let scope = SessionScope::Instance {
        instance_id: "inst-a".into(),
    };
    let mut original = SessionDiary::create(&paths, "old", scope.clone(), &redactor).unwrap();
    original.append(&user("a", "branch")).unwrap();
    original.append(&call("a", "w", 0)).unwrap();
    original.append(&super::result("a", "w", 0)).unwrap();
    let untouched = fs::read(original.path()).unwrap();
    let fork = fork_session(original.path(), 2, "new", &paths, &redactor).unwrap();
    assert_eq!(fork.path(), session_path(&paths, &scope, "new").unwrap());
    assert!(fork
        .path()
        .ends_with("instances/inst-a/.dmc/sessions/new.jsonl"));
    let events = read_session(fork.path()).unwrap();
    assert!(matches!(&events[0], DiaryEvent::SessionMeta {
        session_id, scope: fork_scope, forked_from: Some(ForkOrigin { session_id: source, from_seq: 2 }), ..
    } if session_id == "new" && source == "old" && fork_scope == &scope));
    assert_eq!(events[1..], read_session(original.path()).unwrap()[1..3]);
    let fork_path = fork.path().to_owned();
    drop(fork);
    let resumed = resume_session(&fork_path, &redactor).unwrap();
    assert!(matches!(
        resumed.events.last().unwrap(),
        DiaryEvent::ToolResult {
            status: ToolResultStatus::Interrupted,
            ..
        }
    ));
    assert!(fork_session(original.path(), 99, "invalid", &paths, &redactor).is_err());
    assert!(session_path(&paths, &scope, "../escape").is_err());
    assert_eq!(fs::read(original.path()).unwrap(), untouched);
}

#[test]
fn active_turn_reads_only_new_bytes_and_matches_full_history() {
    let (_dir, paths) = paths();
    let redactor = Redactor::with_home("");
    let mut diary = SessionDiary::create(&paths, "tail", SessionScope::Global, &redactor).unwrap();
    let path = diary.path().to_owned();
    diary.append(&user("past", &"p".repeat(32 * 1024))).unwrap();
    drop(diary);
    let mut resumed = resume_session(&path, &redactor).unwrap();
    let mut offset = fs::metadata(&path).unwrap().len();
    for event in [
        user("turn", "go"),
        call("turn", "c", 0),
        super::result("turn", "c", 0),
        DiaryEvent::Compaction {
            summary_card: card(),
            compacted_through_seq: 1,
            created_at: 2,
        },
    ] {
        let seq = resumed.diary.append(&event).unwrap();
        assert_eq!(seq, resumed.events.len() as u64);
        let end = fs::metadata(&path).unwrap().len();
        assert_eq!(resumed.refresh_events().unwrap(), end - offset);
        assert_eq!(resumed.events, read_session(&path).unwrap());
        assert_eq!(resumed.refresh_events().unwrap(), 0);
        offset = end;
    }
    assert_eq!(resumed.compaction_index, Some(5));

    let extra = serde_json::to_vec(&reply("turn", "verified")).unwrap();
    let mut file = OpenOptions::new().append(true).open(&path).unwrap();
    file.write_all(&extra).unwrap();
    file.write_all(b"\n").unwrap();
    assert_eq!(
        resumed.refresh_events().unwrap(),
        fs::metadata(&path).unwrap().len()
    );
    assert_eq!(resumed.events, read_session(&path).unwrap());
    let seq = resumed
        .diary
        .append(&user("next", "after fallback"))
        .unwrap();
    assert_eq!(seq, resumed.events.len() as u64);
    resumed.refresh_events().unwrap();

    let bytes = fs::read(&path).unwrap();
    let replacement = path.with_extension("tmp");
    fs::write(&replacement, bytes).unwrap();
    fs::rename(replacement, &path).unwrap();
    assert_eq!(
        resumed.refresh_events().unwrap_err().code,
        dmc_core::ErrorCode::Conflict
    );
}

#[test]
fn active_turn_rejects_truncation_and_validates_mismatched_history() {
    let (_dir, paths) = paths();
    let redactor = Redactor::with_home("");
    let mut diary = SessionDiary::create(&paths, "short", SessionScope::Global, &redactor).unwrap();
    let path = diary.path().to_owned();
    let cover_len = fs::metadata(&path).unwrap().len();
    diary.append(&user("turn", "original")).unwrap();
    drop(diary);
    let mut resumed = resume_session(&path, &redactor).unwrap();
    let mut file = OpenOptions::new().write(true).open(path).unwrap();
    file.set_len(cover_len).unwrap();
    assert_eq!(
        resumed.refresh_events().unwrap_err().code,
        dmc_core::ErrorCode::Conflict
    );
    file.seek(SeekFrom::End(0)).unwrap();
    file.write_all(b"bad\n").unwrap();
    assert_eq!(
        resumed.refresh_events().unwrap_err().code,
        dmc_core::ErrorCode::InvalidParams
    );
}

#[test]
fn fork_rejects_invalid_redacted_cover_before_publication() {
    let (_dir, paths) = paths();
    let redactor = Redactor::with_home("");
    let scope = SessionScope::Global;
    let diary = SessionDiary::create(&paths, "parent", scope.clone(), &redactor).unwrap();
    redactor.register_batch(&[("secret", "from_seq")]);
    assert!(fork_session(diary.path(), 0, "child", &paths, &redactor).is_err());
    assert!(!session_path(&paths, &scope, "child").unwrap().exists());
    assert_eq!(
        fs::read_dir(diary.path().parent().unwrap())
            .unwrap()
            .count(),
        1
    );
}

#[test]
fn create_diary_publishes_cover_atomically_and_allows_retry_after_failed_cover() {
    let (_dir, paths) = paths();
    let scope = SessionScope::Global;
    let poison_redactor = Redactor::with_home("");
    poison_redactor.register_batch(&[("secret", "atomic_new")]);
    assert!(SessionDiary::create(&paths, "atomic_new", scope.clone(), &poison_redactor).is_err());
    let target = session_path(&paths, &scope, "atomic_new").unwrap();
    assert!(!target.exists());
    assert_eq!(fs::read_dir(target.parent().unwrap()).unwrap().count(), 0);

    let clean_redactor = Redactor::with_home("");
    let created = SessionDiary::create(&paths, "atomic_new", scope, &clean_redactor).unwrap();
    assert_eq!(read_session(created.path()).unwrap().len(), 1);
}

mod history;
mod workbench;
