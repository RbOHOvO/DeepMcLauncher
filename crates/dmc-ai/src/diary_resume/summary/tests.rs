//! 验证冷、热列表一致，坏行、半行、作用域过滤与替换后的缓存失效。

use super::*;
use crate::diary::{ForkOrigin, SessionDiary};
use crate::diary_resume::fork_session;
use dmc_core::security::Redactor;
use dmc_core::storage::FsPaths;
use std::io::Write;
use std::sync::atomic::Ordering;

fn input(text: &str) -> DiaryEvent {
    DiaryEvent::UserInput {
        turn_id: "t".into(),
        text: text.into(),
        attached_run_id: None,
        mode: None,
        images: Vec::new(),
        created_at: 1,
    }
}

#[test]
fn summary_cache_reuses_unchanged_files_and_tracks_appends_forks_and_replacements() {
    let dir = tempfile::tempdir().unwrap();
    let paths = FsPaths::from_roots(dir.path().join("app"), dir.path().join("data"));
    paths.ensure_app_dirs().unwrap();
    paths.ensure_data_dirs().unwrap();
    let scope = SessionScope::Global;
    let redactor = Redactor::with_home("");
    let mut diary = SessionDiary::create(&paths, "a", scope.clone(), &redactor).unwrap();
    diary.append(&input("first")).unwrap();
    let file = diary.path().to_owned();
    let root = file.parent().unwrap();
    let cache = SummaryCache::default();
    let cold = cache.list(root, &scope).unwrap();
    assert_eq!(cold, cache.list(root, &scope).unwrap());
    assert_eq!(cache.scans.load(Ordering::Relaxed), 1);
    assert_eq!(cold[0].event_count, 2);
    let long = "界".repeat(140);
    diary.append(&input(&long)).unwrap();
    let second = cache.list(root, &scope).unwrap();
    assert_eq!(second[0].event_count, 3);
    assert_eq!(
        second[0].last_user_preview.as_deref(),
        Some("界".repeat(120).as_str())
    );
    assert_eq!(cache.scans.load(Ordering::Relaxed), 2);
    drop(diary);
    let fork = fork_session(&file, 1, "b", &paths, &redactor).unwrap();
    let tied = File::open(&file)
        .unwrap()
        .metadata()
        .unwrap()
        .modified()
        .unwrap();
    File::options()
        .write(true)
        .open(fork.path())
        .unwrap()
        .set_modified(tied)
        .unwrap();
    drop(fork);
    let summaries = cache.list(root, &scope).unwrap();
    assert_eq!(
        summaries
            .iter()
            .map(|item| item.session_id.as_str())
            .collect::<Vec<_>>(),
        ["b", "a"]
    );
    assert_eq!(
        summaries[0].forked_from,
        Some(ForkOrigin {
            session_id: "a".into(),
            from_seq: 1
        })
    );
    let replacement = root.join("replacement.tmp");
    let original = fs::read_to_string(&file).unwrap();
    let changed = original.replace(&long, &"改".repeat(140));
    assert_eq!(original.len(), changed.len());
    fs::write(&replacement, changed).unwrap();
    File::options()
        .write(true)
        .open(&replacement)
        .unwrap()
        .set_modified(tied)
        .unwrap();
    fs::rename(replacement, &file).unwrap();
    let replaced = cache.list(root, &scope).unwrap();
    assert_eq!(
        replaced[1].last_user_preview.as_deref(),
        Some("改".repeat(120).as_str())
    );
}

#[test]
fn summary_scan_preserves_bad_line_torn_tail_and_scope_rules() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let global = SessionScope::Global;
    let other = SessionScope::Instance {
        instance_id: "other".into(),
    };
    let create = |name: &str, scope: SessionScope, tail: &str| {
        let event = DiaryEvent::SessionMeta {
            session_id: name.into(),
            scope,
            created_at: 1,
            forked_from: None,
            mcp_tools: None,
        };
        let mut file = File::create(root.join(format!("{name}.jsonl"))).unwrap();
        writeln!(file, "{}", serde_json::to_string(&event).unwrap()).unwrap();
        file.write_all(tail.as_bytes()).unwrap();
    };
    create("torn", global.clone(), "{");
    create(
        "invalid",
        global.clone(),
        &format!("x\n{}\n", serde_json::to_string(&input("later")).unwrap()),
    );
    create("foreign", other.clone(), "");
    #[cfg(unix)]
    std::os::unix::fs::symlink(root.join("torn.jsonl"), root.join("alias.jsonl")).unwrap();
    let cache = SummaryCache::default();
    let summaries = cache.list(&root, &global).unwrap();
    assert_eq!(summaries.len(), 1);
    assert_eq!(summaries[0].session_id, "torn");
    assert_eq!(summaries[0].event_count, 1);
    assert_eq!(cache.list(&root, &global).unwrap(), summaries);
    assert_eq!(cache.list(&root, &other).unwrap()[0].session_id, "foreign");
}
