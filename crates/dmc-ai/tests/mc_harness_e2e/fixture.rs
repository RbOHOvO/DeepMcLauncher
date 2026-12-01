//! Temporary app, encrypted model profile, desktop session and stored JAR fixtures.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use dmc_ai::DesktopBridge;
use dmc_core::{AppCore, CallRequest, DmcResult};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use crate::{
    common::Fixture,
    sse::{batch, call, done, result, Server},
};

pub const INSTANCE: &str = "mc-fixture";
pub const API_KEY: &str = "sk-test-fixture-encrypted-model-credential";

pub struct Harness {
    pub core: Arc<AppCore>,
    pub bridge: DesktopBridge,
    pub root: PathBuf,
    temp: tempfile::TempDir,
}

pub fn scope() -> Value {
    json!({"kind":"instance","instance_id":INSTANCE})
}

impl Harness {
    pub async fn new() -> Self {
        let fixture = Fixture::new();
        let root = fixture.instance(INSTANCE).await;
        let bridge = DesktopBridge::new(fixture.core.clone());
        Self {
            core: fixture.core,
            bridge,
            root,
            temp: fixture._temp,
        }
    }

    pub fn reopen(self) -> Self {
        Self::resume(self.suspend())
    }

    pub fn suspend(self) -> tempfile::TempDir {
        let Self {
            core, bridge, temp, ..
        } = self;
        drop(bridge);
        drop(core);
        temp
    }

    pub fn resume(temp: tempfile::TempDir) -> Self {
        let core = Arc::new(AppCore::open(Fixture::paths(&temp)).unwrap());
        let root = core.instance_dir(INSTANCE).unwrap();
        let bridge = DesktopBridge::new(core.clone());
        Self {
            core,
            bridge,
            root,
            temp,
        }
    }

    pub fn clone_root(&self, id: &str) -> PathBuf {
        self.core.paths().unwrap().data_root.join("clones").join(id)
    }

    pub async fn connect(&self, server: &Server) {
        self.core
            .mutate_config(|c| {
                c.ai_enabled = true;
                Ok(())
            })
            .await
            .unwrap();
        let saved = self.invoke("ai.profile_upsert", json!({
            "id":"local-model","name":"Loopback fixture","model_id":"deepseek-reasoner",
            "base_url":server.base,"is_active":true,"api_key":API_KEY,"context_window":65536,
            "reasoning_replay_policy":"preserve_across_turns_with_tools"
        })).await;
        assert_eq!(saved["has_api_key"], true);
        let vault = fs::read(self.core.paths().unwrap().app_dir.join("credentials.enc")).unwrap();
        assert!(!vault.is_empty());
        assert!(!vault
            .windows(API_KEY.len())
            .any(|s| s == API_KEY.as_bytes()));
    }

    pub async fn try_invoke(&self, command: &str, params: Value) -> DmcResult<Value> {
        let request = CallRequest {
            command: command.into(),
            params,
            confirm_token: None,
        };
        tokio::time::timeout(
            Duration::from_secs(90),
            self.bridge
                .invoke_desktop(request, CancellationToken::new()),
        )
        .await
        .unwrap_or_else(|_| panic!("desktop command {command} timed out"))
    }

    pub async fn invoke(&self, command: &str, params: Value) -> Value {
        self.try_invoke(command, params)
            .await
            .unwrap_or_else(|e| panic!("{command}: {e}"))
    }

    pub async fn send(&self, sid: &str, text: &str, mode: &str, preset: Option<&str>) -> Value {
        self.invoke(
            "ai.send_message",
            json!({
                "scope":scope(),"session_id":sid,"text":text,"mode":mode,"preset_id":preset
            }),
        )
        .await
    }

    pub async fn tool(
        &self,
        server: &Server,
        sid: &str,
        id: &str,
        cmd: &str,
        args: Value,
    ) -> Value {
        server.push(batch(vec![call(0, id, cmd, args)]));
        server.push(done("Settled."));
        let turn = self.send(sid, cmd, "default", None).await;
        assert_eq!(turn["status"]["kind"], "completed", "{cmd}: {turn}");
        result(&server.last(), id)
    }
}

pub fn jar(path: &Path, descriptor: Value) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(
        path,
        stored_zip(&[("fabric.mod.json", &serde_json::to_vec(&descriptor).unwrap())]),
    )
    .unwrap();
}

// ZIP32 stored entries suffice for descriptors, nested JARs and entry-count boundary tests.
// Emit both headers so the real inspector can verify sizes/offsets and directory structure.
pub fn stored_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    fn words(out: &mut Vec<u8>, fields: &[u16]) {
        for field in fields {
            out.extend(field.to_le_bytes());
        }
    }
    fn dwords(out: &mut Vec<u8>, fields: &[u32]) {
        for field in fields {
            out.extend(field.to_le_bytes());
        }
    }
    let mut local = Vec::new();
    let mut directory = Vec::new();
    for &(name, data) in entries {
        let mut crc = u32::MAX;
        for byte in data {
            crc ^= u32::from(*byte);
            for _ in 0..8 {
                crc = (crc >> 1) ^ (0xedb88320 & 0u32.wrapping_sub(crc & 1));
            }
        }
        let size = u32::try_from(data.len()).unwrap();
        let offset = u32::try_from(local.len()).unwrap();
        let len = u16::try_from(name.len()).unwrap();
        dwords(&mut local, &[0x04034b50]);
        dwords(&mut directory, &[0x02014b50]);
        words(&mut directory, &[20]);
        for header in [&mut local, &mut directory] {
            words(header, &[20, 0x800, 0, 0, 0x21]);
            dwords(header, &[!crc, size, size]);
            words(header, &[len, 0]);
        }
        words(&mut directory, &[0, 0, 0]);
        dwords(&mut directory, &[0, offset]);
        directory.extend(name.as_bytes());
        local.extend(name.as_bytes());
        local.extend(data);
    }
    let offset = u32::try_from(local.len()).unwrap();
    let size = u32::try_from(directory.len()).unwrap();
    let count = u16::try_from(entries.len()).unwrap();
    local.extend(directory);
    dwords(&mut local, &[0x06054b50]);
    words(&mut local, &[0, 0, count, count]);
    dwords(&mut local, &[size, offset]);
    words(&mut local, &[0]);
    local
}

/// Exercise the same scheduler, L3 responder and child process without an HTTP listener.
#[tokio::test]
async fn offline_approved_custom_java_launch_reaches_tracked_exit() {
    use dmc_ai::{
        diary::{DiaryEvent, ToolResultStatus},
        scheduler::{ToolBatch, ToolBatchScheduler},
        tools::{BuiltinCatalogVersion, FrozenTools},
        undo::TurnUndoTracker,
        HarnessMode, TOPIC_DESKTOP_L3_APPROVAL_REQUESTED,
    };
    use dmc_core::{L3Decision, LoaderKind};

    let h = Harness::new().await;
    crate::repair::install_java(&h).await;
    let mut cfg = h.core.load_instance(INSTANCE).unwrap();
    cfg.game.loader = LoaderKind::Vanilla;
    cfg.game.loader_version.clear();
    h.core.save_instance(&mut cfg).await.unwrap();
    for mirror in h.core.mirrors().active_snapshots() {
        h.core
            .mirrors()
            .set_mirror_enabled(mirror.mirror.id(), false);
    }
    let sid = "offline-java";
    let mut diary = h
        .bridge
        .workbench()
        .open_or_create_session(&serde_json::from_value(scope()).unwrap(), sid)
        .unwrap()
        .diary;
    let scheduler = ToolBatchScheduler::new(
        h.core.clone(),
        FrozenTools::for_version(BuiltinCatalogVersion::V2),
    )
    .with_l3_approval_handler(h.bridge.approval_hub().clone());
    let clone = crate::common::owned_clone(&scheduler, &mut diary, INSTANCE).await;
    let calls = [crate::common::call(
        0,
        "mc.launch",
        json!({"clone_id":clone}),
    )];
    let mut tracker = TurnUndoTracker::new("launch");
    let batch = scheduler.run_harness_batch(
        ToolBatch {
            session_id: sid,
            turn_id: "launch",
            calls: &calls,
        },
        &mut diary,
        &mut tracker,
        CancellationToken::new(),
        None,
        HarnessMode::Default,
    );
    let mut events = h.core.events().subscribe();
    let mut exits = h.core.events().subscribe();
    let (out, ()) = tokio::time::timeout(Duration::from_secs(20), async {
        tokio::join!(batch, async {
            loop {
                let evt = events.recv().await.unwrap();
                if evt.topic == TOPIC_DESKTOP_L3_APPROVAL_REQUESTED {
                    assert_eq!(evt.payload["origin_session_id"], sid);
                    assert_eq!(evt.payload["fixed_timeout_secs"], 60);
                    assert!(h
                        .bridge
                        .resolve_l3_approval(
                            evt.payload["request_id"].as_str().unwrap(),
                            L3Decision::Approved
                        )
                        .unwrap());
                    break;
                }
            }
        })
    })
    .await
    .expect("approved launcher did not return");
    let out = out.unwrap();
    let DiaryEvent::ToolResult {
        status, content, ..
    } = &out.results[0]
    else {
        panic!("missing launch receipt")
    };
    assert_eq!(status, &ToolResultStatus::Ok, "{content}");
    let run = content["run_id"].as_str().unwrap();
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let evt = exits.recv().await.unwrap();
            if evt.topic == dmc_core::events::TOPIC_MC_PROCESS_STATE
                && evt.payload["run_id"] == run
                && evt.payload["state"] == "EXITED"
            {
                assert_eq!(evt.payload["exit_code"], 0);
                break;
            }
        }
    })
    .await
    .expect("no exit event for approved child");
    let record = h.core.db().unwrap().get_run(run).unwrap().unwrap();
    assert_eq!(record.clone_id.as_deref(), Some(clone.as_str()));
    assert_eq!(record.exit_code, Some(0));
    assert!(record.pid.is_some());
}
