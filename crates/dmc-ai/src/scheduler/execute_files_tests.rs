//! Verify a turn using Windows path separators can undo both a config edit and a mod toggle.

use std::{fs, sync::Arc};

use dmc_core::{storage::FsPaths, AppCore};
use serde_json::json;
use tokio_util::sync::CancellationToken;

use crate::diary::{SessionDiary, SessionScope};
use crate::llm_sse::StreamToolCall;
use crate::scheduler::{ToolBatch, ToolBatchScheduler};
use crate::tools::FrozenTools;
use crate::undo::{execute_turn_undo, TurnUndoOutcome, TurnUndoTracker};

#[tokio::test]
async fn backslash_mutations_share_snapshot_and_undo_keys() {
    let temp = tempfile::tempdir().unwrap();
    let paths = FsPaths::from_roots(temp.path().join("app"), temp.path().join("data"));
    let core = Arc::new(AppCore::open(paths.clone()).unwrap());
    let id = "undo";
    core.create_instance(&crate::tests::instance(id))
        .await
        .unwrap();
    let root = core.instance_dir(id).unwrap();
    let config = root.join("config/settings.toml");
    let jar = root.join("mods/demo.jar");
    for path in [&config, &jar] {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
    }
    fs::write(&config, "before").unwrap();
    fs::write(&jar, b"demo").unwrap();
    let scheduler = ToolBatchScheduler::new(core.clone(), FrozenTools::build_default());
    let mut diary =
        SessionDiary::create(&paths, "session", SessionScope::Global, core.redactor()).unwrap();
    let calls = [
        StreamToolCall {
            index: 0,
            id: "edit".into(),
            name: "workspace__edit".into(),
            arguments: json!({"instance_id":id,"rel_path":r"config\settings.toml","old":"before","new":"after"}),
        },
        StreamToolCall {
            index: 1,
            id: "toggle".into(),
            name: "mod__toggle".into(),
            arguments: json!({"instance_id":id,"rel_path":r"mods\demo.jar","enabled":false}),
        },
    ];
    let batch = ToolBatch {
        session_id: "session",
        turn_id: "turn",
        calls: &calls,
    };
    let mut tracker = TurnUndoTracker::new("turn");
    scheduler
        .run_batch(batch, &mut diary, &mut tracker, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(fs::read_to_string(&config).unwrap(), "after");
    assert!(root.join("mods/demo.jar.disabled").is_file());
    let mut anchor = tracker.turn_ref(id).unwrap().clone();
    assert_eq!(
        anchor
            .target_fingerprints
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        [
            "config/settings.toml",
            "mods/demo.jar",
            "mods/demo.jar.disabled"
        ]
    );
    assert_eq!(
        execute_turn_undo(&core, &mut anchor).await.unwrap(),
        TurnUndoOutcome::RolledBack
    );
    assert_eq!(fs::read_to_string(config).unwrap(), "before");
    assert_eq!(fs::read(jar).unwrap(), b"demo");
    assert!(!root.join("mods/demo.jar.disabled").exists());
}
