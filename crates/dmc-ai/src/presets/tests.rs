//! Exercise the persisted registry, scope and revision guards and turn-local replay.

use super::*;
use crate::desktop_schema::{AiPresetsDeleteParams, AiPresetsUpsertParams};
use crate::prompt::{HostSummary, Prompt, ResolvedReasoningPolicy};
use crate::tools::FrozenTools;
use dmc_core::storage::FsPaths;
use dmc_core::{AppCore, ErrorCode};
use serde_json::json;

fn fixture() -> (tempfile::TempDir, std::sync::Arc<AppCore>) {
    let dir = tempfile::tempdir().unwrap();
    let app = AppCore::open(FsPaths::from_roots(
        dir.path().join("app"),
        dir.path().join("data"),
    ))
    .unwrap();
    (dir, std::sync::Arc::new(app))
}

fn custom(cmd: &str, instruction: &str, revision: u64) -> AiPresetsUpsertParams {
    serde_json::from_value(json!({
        "expected_revision":revision,
        "preset":{"id":"user.render","cmd":cmd,"name":"渲染排查","system_template":instruction}
    }))
    .unwrap()
}

#[test]
fn revision_scope_enablement_and_private_file_round_trip() {
    let (_dir, core) = fixture();
    let store = PresetStore::new(core.clone());
    let all = store.list().unwrap();
    assert_eq!(all.presets.len(), 6);
    assert!(all.resolve("builtin.crash", &SessionScope::Global).is_err());
    let instruction = "Check \"renderer\".\n试启动\\日志 #1";
    store
        .upsert(custom("render-debug", instruction, 0))
        .unwrap();
    let path = core.paths().unwrap().app_dir.join("presets.toml");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    assert!(std::fs::read_to_string(path)
        .unwrap()
        .contains("[[presets]]"));
    let saved = store
        .list()
        .unwrap()
        .resolve("user.render", &SessionScope::Global)
        .unwrap();
    assert_eq!(saved.preset.system_template, instruction);
    assert_eq!(saved.template_revision, 1);
    let stale = store.delete(AiPresetsDeleteParams {
        expected_revision: 0,
        id: "user.render".into(),
    });
    assert_eq!(stale.err().unwrap().code, ErrorCode::Conflict);
    let disabled = store
        .upsert(AiPresetsUpsertParams::Builtin {
            expected_revision: 1,
            id: "builtin.perf".into(),
            enabled: false,
        })
        .unwrap();
    assert!(disabled
        .resolve("builtin.perf", &SessionScope::Global)
        .is_err());
    let list = store
        .delete(AiPresetsDeleteParams {
            expected_revision: 2,
            id: "user.render".into(),
        })
        .unwrap();
    assert_eq!(list.revision, 3);
    assert!(list.resolve("user.render", &SessionScope::Global).is_err());
}

#[test]
fn collisions_secrets_bounds_and_unknown_fields_rejected() {
    let (_dir, core) = fixture();
    core.redactor()
        .register("fixture", "fixture-private-preset-marker");
    let store = PresetStore::new(core.clone());
    for cmd in ["Compact", "new", "plugins", "CRASH", "中文", "two words"] {
        assert!(store.upsert(custom(cmd, "valid", 0)).is_err());
    }
    assert!(store
        .upsert(custom("ok", "fixture-private-preset-marker", 0))
        .is_err());
    assert!(store.upsert(custom("ok", &"x".repeat(4097), 0)).is_err());
    assert!(serde_json::from_value::<AiPresetsUpsertParams>(json!({
        "expected_revision":0,"enabled":true,"id":"builtin.crash","host_override":"x"
    }))
    .is_err());
    assert_eq!(store.list().unwrap().revision, 0);
}

#[test]
fn paired_instruction_is_replayed_after_edit_and_orphan_is_ignored() {
    let (_dir, core) = fixture();
    let store = PresetStore::new(core.clone());
    let saved = store
        .upsert(custom("render", "original workflow", 0))
        .unwrap()
        .resolve("user.render", &SessionScope::Global)
        .unwrap();
    let mut diary = crate::diary::SessionDiary::create(
        core.paths().unwrap(),
        "source",
        SessionScope::Global,
        core.redactor(),
    )
    .unwrap();
    let user = |turn_id: &str| DiaryEvent::UserInput {
        turn_id: turn_id.into(),
        text: "check".into(),
        attached_run_id: None,
        mode: None,
        images: vec![],
        created_at: 0,
    };
    diary
        .append(&saved.clone().activation("abandoned"))
        .unwrap();
    diary.append(&user("other")).unwrap();
    diary.append(&saved.activation("active")).unwrap();
    diary.append(&user("active")).unwrap();
    store.upsert(custom("render", "new workflow", 1)).unwrap();
    let branch = crate::diary_resume::fork_session(
        diary.path(),
        4,
        "child",
        core.paths().unwrap(),
        core.redactor(),
    )
    .unwrap();
    let prompt = Prompt::new(
        FrozenTools::build_default(),
        &HostSummary {
            os: "test".into(),
            chip: "test".into(),
            memory_mib: 123,
        },
        None,
        None,
        core.redactor(),
    )
    .unwrap();
    for path in [diary.path(), branch.path()] {
        let events = crate::diary_resume::read_session(path).unwrap();
        let tail = prompt
            .messages(
                &events,
                ResolvedReasoningPolicy::Omit,
                None,
                core.redactor(),
            )
            .unwrap();
        let text = tail.messages.last().unwrap()["content"].as_str().unwrap();
        assert!(text.starts_with("check"));
        assert_eq!(text.matches("original workflow").count(), 1);
        assert!(!text.contains("new workflow"));
        assert!(tail.messages[..2]
            .iter()
            .all(|m| !m.to_string().contains("original workflow")));
    }
}

#[test]
fn only_one_concurrent_editor_can_commit_and_custom_limit_is_enforced() {
    let (_dir, core) = fixture();
    let store = PresetStore::new(core.clone());
    std::thread::scope(|threads| {
        let left = threads.spawn(|| store.upsert(custom("left", "first", 0)));
        let right = threads.spawn(|| store.upsert(custom("right", "second", 0)));
        let results = [left.join().unwrap(), right.join().unwrap()];
        assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
        assert_eq!(
            results.into_iter().find_map(Result::err).unwrap().code,
            ErrorCode::Conflict
        );
    });
    let create = |idx| AiPresetsUpsertParams::Custom {
        expected_revision: idx,
        preset: Preset {
            id: format!("user.p{idx}"),
            name: "preset".into(),
            cmd: format!("p{idx}"),
            system_template: "Inspect.".into(),
            scope: PresetScope::Global,
        },
    };
    for i in 1..32 {
        store.upsert(create(i)).unwrap();
    }
    assert!(store.upsert(create(32)).is_err());
    assert_eq!(store.list().unwrap().presets.len(), 38);
    assert!(store
        .list()
        .unwrap()
        .resolve(
            "user.p1",
            &SessionScope::Instance {
                instance_id: "i".into()
            }
        )
        .is_err());
}

#[test]
fn hand_edited_design_example_and_multiline_templates_load() {
    let text = r#"schema_version = 1
[builtins]
disabled = ['builtin.perf'] # hand edited
[[presets]]
id = "user.render-debug"
name = '渲染排查'
cmd = 'render-debug'
system_template = """
先检查渲染器。
Then inspect Mixin: "renderer".
"""
"#;
    let state = codec::decode(text).unwrap();
    assert_eq!(state.schema_version, 1);
    assert!(state.builtins.disabled.contains("builtin.perf"));
    assert_eq!(
        state.presets[0].preset.system_template,
        "先检查渲染器。\nThen inspect Mixin: \"renderer\".\n"
    );
    assert!(codec::decode(&text.replace(
        "schema_version = 1",
        "schema_version = 1\nschema_version = 1"
    ))
    .is_err());
}

#[test]
fn current_credentials_are_masked_during_diary_and_model_replay() {
    let (_dir, core) = fixture();
    let store = PresetStore::new(core.clone());
    let saved = store
        .upsert(custom("verify", "old-marker and later-marker", 0))
        .unwrap()
        .resolve("user.render", &SessionScope::Global)
        .unwrap();
    core.redactor().register("token", "old-marker");
    let mut diary = crate::diary::SessionDiary::create(
        core.paths().unwrap(),
        "s",
        SessionScope::Global,
        core.redactor(),
    )
    .unwrap();
    diary.append(&saved.activation("turn")).unwrap();
    diary
        .append(&DiaryEvent::UserInput {
            turn_id: "turn".into(),
            text: "go".into(),
            attached_run_id: None,
            mode: None,
            images: vec![],
            created_at: 0,
        })
        .unwrap();
    let raw = std::fs::read_to_string(diary.path()).unwrap();
    assert!(!raw.contains("old-marker"));
    assert!(raw.contains("<REDACTED:token>"));
    core.redactor().register("token", "later-marker");
    let events = crate::diary_resume::read_session(diary.path()).unwrap();
    let prompt = Prompt::new(
        FrozenTools::build_default(),
        &HostSummary {
            os: "test".into(),
            chip: "test".into(),
            memory_mib: 0,
        },
        None,
        None,
        core.redactor(),
    )
    .unwrap();
    let replay = prompt
        .messages(
            &events,
            ResolvedReasoningPolicy::Omit,
            None,
            core.redactor(),
        )
        .unwrap();
    let content = replay.messages.last().unwrap()["content"].as_str().unwrap();
    assert_eq!(content.matches("<REDACTED:token>").count(), 2);
    assert!(!content.contains("later-marker"));
    // A dictionary update must still permit deletion of the affected saved template.
    store
        .delete(AiPresetsDeleteParams {
            expected_revision: 1,
            id: "user.render".into(),
        })
        .unwrap();
}

#[test]
fn cached_list_tracks_external_edits_replacements_errors_and_removal() {
    use std::{fs, sync::Arc};

    let (_dir, core) = fixture();
    let store = PresetStore::new(core.clone());
    store.upsert(custom("render", "first", 0)).unwrap();
    let path = core.paths().unwrap().app_dir.join("presets.toml");
    let original = fs::read_to_string(&path).unwrap();
    let modified = fs::metadata(&path).unwrap().modified().unwrap();
    let write_same_mtime = |dest: &std::path::Path, text: &str| {
        fs::write(dest, text).unwrap();
        fs::File::options()
            .write(true)
            .open(dest)
            .unwrap()
            .set_modified(modified)
            .unwrap();
    };
    let cached = store.list().unwrap();
    assert!(Arc::ptr_eq(&cached, &store.list().unwrap()));
    let revised = original.replacen("revision = 1", "revision = 7", 1);
    write_same_mtime(&path, &revised);
    assert_eq!(store.list().unwrap().revision, 7);
    assert_eq!(
        store
            .upsert(custom("render", "stale", 1))
            .err()
            .unwrap()
            .code,
        ErrorCode::Conflict
    );

    let replacement = path.with_extension("replacement");
    write_same_mtime(&replacement, &revised.replace("first", "other"));
    fs::rename(replacement, &path).unwrap();
    assert_eq!(
        store
            .list()
            .unwrap()
            .resolve("user.render", &SessionScope::Global)
            .unwrap()
            .preset
            .system_template,
        "other"
    );
    fs::write(&path, "invalid").unwrap();
    assert!(store.list().is_err());
    fs::remove_file(&path).unwrap();
    assert_eq!(store.list().unwrap().revision, 0);
    #[cfg(unix)]
    {
        let target = path.with_extension("target");
        fs::write(&target, original).unwrap();
        std::os::unix::fs::symlink(target, &path).unwrap();
        assert!(store.list().is_err());
    }
}

#[test]
fn stale_numeric_preset_revision_rejected_after_equal_revision_manual_edit_and_relist() {
    use std::fs;
    let (_dir, core) = fixture();
    let store = PresetStore::new(core.clone());
    let original = store.upsert(custom("render", "first", 0)).unwrap();
    let path = core.paths().unwrap().app_dir.join("presets.toml");
    let bytes = fs::read_to_string(&path).unwrap().replace("first", "other");
    fs::write(&path, &bytes).unwrap();

    // Another window can refresh the registry without authorizing the older editor.
    let fresh = store.list().unwrap();
    assert!(fresh.revision > original.revision);
    let reopened = PresetStore::new(core);
    assert_eq!(reopened.list().unwrap().revision, fresh.revision);
    let stale = reopened.upsert(custom("render", "stale save", original.revision));
    assert_eq!(stale.err().unwrap().code, ErrorCode::Conflict);
    assert_eq!(fs::read_to_string(&path).unwrap(), bytes);
    reopened
        .upsert(custom("render", "fresh save", fresh.revision))
        .unwrap();
}

#[test]
fn comment_only_preset_edit_conflicts_before_any_reload() {
    use std::{fs, io::Write};
    let (_dir, core) = fixture();
    let store = PresetStore::new(core.clone());
    let saved = store.upsert(custom("render", "first", 0)).unwrap();
    let path = core.paths().unwrap().app_dir.join("presets.toml");
    fs::File::options()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(b"# edited manually\n")
        .unwrap();
    assert_eq!(
        store
            .delete(AiPresetsDeleteParams {
                expected_revision: saved.revision,
                id: "user.render".into(),
            })
            .err()
            .unwrap()
            .code,
        ErrorCode::Conflict
    );
    assert!(fs::read_to_string(&path)
        .unwrap()
        .contains("# edited manually"));
}
