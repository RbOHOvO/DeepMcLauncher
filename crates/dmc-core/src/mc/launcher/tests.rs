//! Shared launch-command, event, and process lifecycle fixtures.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::Mutex;

use super::*;
use crate::error::DmcResult;
use crate::events::{
    EventBus, McLogBatch, McProcessStateEvent, TOPIC_MC_LOG_BATCH, TOPIC_MC_PROCESS_STATE,
};
use crate::java::platform::{HostOs, HostPlatform};
use crate::mc::manifest::VersionJson;
use crate::mc::pool::SharedPool;
use crate::types::{
    ActiveRunRecord, GameSpec, InstanceConfig, LaunchAuthTokens, LoaderKind, RunState, TargetArch,
};

fn sample_instance(mc_version: &str, extra_jvm: Vec<String>, quick_play: &str) -> InstanceConfig {
    let mut cfg = InstanceConfig::new(
        "inst_test",
        "Test Pack",
        "2026-11-24T10:00:00Z",
        GameSpec {
            mc_version: mc_version.to_string(),
            loader: LoaderKind::Vanilla,
            loader_version: String::new(),
        },
    );
    cfg.runtime.extra_jvm_args = extra_jvm;
    cfg.runtime.quick_play_server = quick_play.to_string();
    cfg
}

fn sample_version(mc_version: &str, include_osx_first_thread: bool) -> VersionJson {
    let jvm_first = if include_osx_first_thread {
        r#"{ "rules": [{ "action": "allow", "os": { "name": "osx" } }], "value": "-XstartOnFirstThread" },"#
    } else {
        ""
    };
    let json = format!(
        r#"{{
            "id": "{mc_version}",
            "mainClass": "net.minecraft.client.main.Main",
            "assets": "17",
            "arguments": {{
                "jvm": [{jvm_first} "-cp", "${{classpath}}"],
                "game": ["--username", "${{auth_player_name}}", "--accessToken", "${{auth_access_token}}"]
            }}
        }}"#
    );
    serde_json::from_str(&json).expect("parse version")
}

fn sample_auth() -> LaunchAuthTokens {
    LaunchAuthTokens {
        username: "Alex".to_string(),
        uuid: "00000000-0000-0000-0000-000000000002".to_string(),
        access_token: "super_secret_mc_jwt_token_value".to_string(),
        user_type: "msa".to_string(),
        xuid: None,
        client_id: None,
        extra_jvm_args: vec![
            "-javaagent:/pool/tools/authlib-injector.jar=https://skin.example".to_string(),
        ],
    }
}

struct RecordingHook {
    events: Mutex<Vec<String>>,
    cancel_on_starting: Option<tokio_util::sync::CancellationToken>,
}

impl RecordingHook {
    fn new() -> Self {
        Self {
            events: Mutex::new(Vec::new()),
            cancel_on_starting: None,
        }
    }
}

#[async_trait]
impl RunLifecycleHook for RecordingHook {
    async fn on_starting(&self, record: &ActiveRunRecord) -> DmcResult<()> {
        assert_eq!(record.state, RunState::Starting);
        assert!(record.pid.is_none());
        self.events.lock().await.push("STARTING".to_string());
        if let Some(cancel) = &self.cancel_on_starting {
            cancel.cancel();
        }
        Ok(())
    }

    async fn on_running(
        &self,
        _run_id: &str,
        pid: u32,
        _proc_start_time_ns: Option<i64>,
    ) -> DmcResult<()> {
        assert!(pid > 0);
        self.events.lock().await.push(format!("RUNNING:{pid}"));
        Ok(())
    }

    async fn on_exited(&self, _run_id: &str, exit_code: Option<i32>) -> DmcResult<()> {
        self.events
            .lock()
            .await
            .push(format!("EXITED:{exit_code:?}"));
        Ok(())
    }
}

mod auth_classpath;
mod lifecycle;
mod logs;
mod platform;
