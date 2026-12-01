//! M3 集成用例共用的真实应用核心及冻结工具调用构造。

use std::{fs, path::PathBuf, sync::Arc};

use dmc_ai::llm_sse::StreamToolCall;
use dmc_core::storage::FsPaths;
use dmc_core::{AppCore, GameSpec, InstanceConfig, LoaderKind};
use serde_json::Value;

pub struct Fixture {
    pub _temp: tempfile::TempDir,
    pub core: Arc<AppCore>,
}

impl Fixture {
    pub fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let core = Arc::new(AppCore::open(Self::paths(&temp)).unwrap());
        Self { _temp: temp, core }
    }

    pub fn paths(temp: &tempfile::TempDir) -> FsPaths {
        FsPaths::from_roots(temp.path().join("app"), temp.path().join("data"))
    }

    pub async fn instance(&self, id: &str) -> PathBuf {
        self.core
            .create_instance(&InstanceConfig::new(
                id,
                "测试版本",
                "2026-11-25T00:00:00Z",
                GameSpec {
                    mc_version: "1.21.1".into(),
                    loader: LoaderKind::Fabric,
                    loader_version: "0.16.10".into(),
                },
            ))
            .await
            .unwrap();
        let root = self.core.instance_dir(id).unwrap();
        fs::create_dir_all(root.join("config")).unwrap();
        fs::write(root.join("config/settings.toml"), "value = 0").unwrap();
        root
    }
}

#[allow(dead_code)]
pub fn call(index: usize, name: &str, arguments: Value) -> StreamToolCall {
    StreamToolCall {
        index,
        id: format!("call_{index}"),
        name: dmc_ai::tools::encode_tool_name(name),
        arguments,
    }
}

/// Create the clone through the owning branch's tool dispatcher so later operations use its ledger.
#[allow(dead_code)]
pub async fn owned_clone(
    scheduler: &dmc_ai::scheduler::ToolBatchScheduler,
    diary: &mut dmc_ai::diary::SessionDiary,
    instance: &str,
) -> String {
    use dmc_ai::diary::{DiaryEvent, ToolResultStatus};
    use dmc_ai::scheduler::ToolBatch;
    use dmc_ai::undo::TurnUndoTracker;
    let session = diary
        .path()
        .file_stem()
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    let turn = ulid::Ulid::new().to_string();
    let calls = [call(
        0,
        "instance.clone",
        serde_json::json!({"instance_id":instance}),
    )];
    let result = scheduler
        .run_batch(
            ToolBatch {
                session_id: &session,
                turn_id: &turn,
                calls: &calls,
            },
            diary,
            &mut TurnUndoTracker::new(&turn),
            tokio_util::sync::CancellationToken::new(),
        )
        .await
        .unwrap();
    let DiaryEvent::ToolResult {
        status: ToolResultStatus::Ok,
        content,
        ..
    } = &result.results[0]
    else {
        panic!(
            "failed to create a branch-owned clone: {:?}",
            result.results
        )
    };
    content["clone_id"].as_str().unwrap().to_owned()
}

// 旧有离线夹具在退出前登记真实试启动会捕获的文件指纹。
#[allow(dead_code)]
pub async fn verify_trial(
    fixture: &Fixture,
    instance: &str,
    clone: &str,
    run: &str,
    paths: &[&str],
) {
    let root = fixture
        .core
        .paths()
        .unwrap()
        .data_root
        .join("clones")
        .join(clone);
    let meta_path = root.join("clone_meta.json");
    let mut meta: Value = serde_json::from_slice(&fs::read(&meta_path).unwrap()).unwrap();
    let fingerprints = std::iter::once("instance.toml")
        .chain(paths.iter().copied())
        .map(|rel| {
            (
                rel,
                dmc_core::storage::sha256_file_sync(&root.join(rel)).unwrap(),
            )
        })
        .collect::<std::collections::BTreeMap<_, _>>();
    meta["pending_trial_run_id"] = serde_json::json!(run);
    meta["launch_fingerprints"] = serde_json::json!(fingerprints);
    fs::write(&meta_path, serde_json::to_vec(&meta).unwrap()).unwrap();
    let db = fixture.core.db().unwrap();
    db.insert_run_starting(run, instance, Some(clone)).unwrap();
    db.record_run_starting_pid(run, std::process::id()).unwrap();
    db.mark_run_exited(run).unwrap();
    assert!(
        fixture
            .core
            .mark_clone_trial_verified(clone, run)
            .await
            .unwrap()
            .trial_verified
    );
}
