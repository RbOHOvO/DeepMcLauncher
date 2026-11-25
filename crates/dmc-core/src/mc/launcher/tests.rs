//! 启动器命令行拼装、平台标志去重、50ms 脱敏日志批流与脱管子进程生命周期单测（共 4 项）。
//! Unit tests for launch command assembly, log redaction batching, and subprocess lifecycle.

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
        extra_jvm_args: vec![
            "-javaagent:/pool/tools/authlib-injector.jar=https://skin.example".to_string(),
        ],
    }
}

#[test]
fn macos_adds_start_on_first_thread_once_and_never_leaks_token_in_debug() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let pool = SharedPool::from_data_root(tmp.path());
    let auth = sample_auth();

    // Case 1: manifest lacks -XstartOnFirstThread -> auto-added on macOS.
    let inst = sample_instance("1.21.1", vec![], "play.example.net:25565");
    let ver_without = sample_version("1.21.1", false);
    let cmd1 = build_launch_command(&LaunchBuildInput {
        instance: &inst,
        game_dir: tmp.path(),
        is_clone: false,
        java_path: PathBuf::from("/usr/bin/java"),
        pool: &pool,
        version: &ver_without,
        loader_patch: None,
        auth: &auth,
        host: HostPlatform::new(HostOs::MacOs, TargetArch::Arm64),
        system_total_memory_mb: Some(16_384),
        quick_play_override: None,
    })
    .expect("build launch cmd");

    assert_eq!(
        cmd1.args
            .iter()
            .filter(|a| a.as_str() == "-XstartOnFirstThread")
            .count(),
        1
    );
    assert!(cmd1.args.contains(&"--quickPlayMultiplayer".to_string()));
    assert!(cmd1.args.contains(&"play.example.net:25565".to_string()));

    // Debug representation must redact the token!
    let debug_str = format!("{cmd1:?}");
    assert!(!debug_str.contains("super_secret_mc_jwt_token_value"));
    assert!(debug_str.contains("<REDACTED:mc_token>"));

    // Case 2: manifest + user already have -XstartOnFirstThread -> not duplicated.
    let ver_with = sample_version("1.21.1", true);
    let cmd2 = build_launch_command(&LaunchBuildInput {
        instance: &inst,
        game_dir: tmp.path(),
        is_clone: false,
        java_path: PathBuf::from("/usr/bin/java"),
        pool: &pool,
        version: &ver_with,
        loader_patch: None,
        auth: &auth,
        host: HostPlatform::new(HostOs::MacOs, TargetArch::Arm64),
        system_total_memory_mb: Some(16_384),
        quick_play_override: None,
    })
    .expect("build launch cmd with existing flag");
    assert_eq!(
        cmd2.args
            .iter()
            .filter(|a| a.as_str() == "-XstartOnFirstThread")
            .count(),
        1
    );
}

#[test]
fn quick_play_switches_between_modern_and_legacy_flags_and_windows_adds_utf8() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let pool = SharedPool::from_data_root(tmp.path());
    let auth = sample_auth();

    let inst_legacy = sample_instance("1.18.2", vec![], "mc.old.org:25570");
    let ver_legacy = sample_version("1.18.2", false);
    let cmd_legacy = build_launch_command(&LaunchBuildInput {
        instance: &inst_legacy,
        game_dir: tmp.path(),
        is_clone: false,
        java_path: PathBuf::from("java.exe"),
        pool: &pool,
        version: &ver_legacy,
        loader_patch: None,
        auth: &auth,
        host: HostPlatform::new(HostOs::Windows, TargetArch::X86_64),
        system_total_memory_mb: Some(8_192),
        quick_play_override: None,
    })
    .expect("build legacy win cmd");

    assert!(cmd_legacy
        .args
        .contains(&"-Dfile.encoding=UTF-8".to_string()));
    assert!(!cmd_legacy
        .args
        .contains(&"--quickPlayMultiplayer".to_string()));
    assert!(cmd_legacy.args.contains(&"--server".to_string()));
    assert!(cmd_legacy.args.contains(&"mc.old.org".to_string()));
    assert!(cmd_legacy.args.contains(&"--port".to_string()));
    assert!(cmd_legacy.args.contains(&"25570".to_string()));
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

#[tokio::test]
async fn spawns_process_orders_starting_running_exited_and_redacts_logs() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let bus = EventBus::default();
    let mut rx = bus.subscribe();
    let launcher = ProcessLauncher::new(bus);
    let hook = Arc::new(RecordingHook::new());

    let secret = "tok_live_top_secret_42";
    #[cfg(unix)]
    let spec = LaunchCommandSpec {
        program: PathBuf::from("/bin/sh"),
        args: vec![
            "-c".to_string(),
            format!("echo 'booting --accessToken {secret}'; sleep 0.08; echo 'ready'"),
        ],
        working_dir: tmp.path().to_path_buf(),
        env: BTreeMap::new(),
    };
    #[cfg(windows)]
    let spec = LaunchCommandSpec {
        program: PathBuf::from("cmd"),
        args: vec![
            "/C".to_string(),
            format!("echo booting --accessToken {secret} & echo ready"),
        ],
        working_dir: tmp.path().to_path_buf(),
        env: BTreeMap::new(),
    };

    let redactor: LogRedactorFn = Arc::new(|line: &str| line.to_string());
    let handle = launcher
        .spawn_process(
            "inst_smoke",
            None,
            &spec,
            vec![secret.to_string()],
            redactor,
            hook.clone(),
        )
        .await
        .expect("spawn test process");

    assert!(handle.pid > 0);

    // Wait until process exits and observe log batch + process state events.
    let mut saw_log_batch = false;
    let mut saw_exited = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline && (!saw_log_batch || !saw_exited) {
        if let Ok(Ok(env)) = tokio::time::timeout(Duration::from_millis(200), rx.recv()).await {
            if env.topic == TOPIC_MC_LOG_BATCH {
                let batch: McLogBatch =
                    serde_json::from_value(env.payload).expect("parse McLogBatch");
                for line in &batch.lines {
                    assert!(
                        !line.contains(secret),
                        "secret leaked into EventBus log batch"
                    );
                }
                saw_log_batch = true;
            } else if env.topic == TOPIC_MC_PROCESS_STATE {
                let st: McProcessStateEvent =
                    serde_json::from_value(env.payload).expect("parse McProcessStateEvent");
                if st.state == RunState::Exited {
                    saw_exited = true;
                }
            }
        }
    }

    assert!(saw_log_batch, "expected at least one 50ms McLogBatch event");
    assert!(saw_exited, "expected EXITED McProcessStateEvent");

    let recorded = hook.events.lock().await.clone();
    assert_eq!(recorded.len(), 3);
    assert_eq!(recorded[0], "STARTING");
    assert!(recorded[1].starts_with("RUNNING:"));
    assert_eq!(recorded[2], "EXITED:Some(0)");

    let log_contents = std::fs::read_to_string(&handle.log_file).expect("read persisted log");
    assert!(
        !log_contents.contains(secret),
        "secret leaked into log file"
    );
    assert!(log_contents.contains("<REDACTED:mc_token>"));
    assert!(log_contents.contains("ready"));
}

#[tokio::test]
async fn stop_run_terminates_sleeping_process_gracefully() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let bus = EventBus::default();
    let mut rx = bus.subscribe();
    let launcher = ProcessLauncher::new(bus);
    let hook = Arc::new(RecordingHook::new());

    #[cfg(unix)]
    let spec = LaunchCommandSpec {
        program: PathBuf::from("/bin/sleep"),
        args: vec!["15".to_string()],
        working_dir: tmp.path().to_path_buf(),
        env: BTreeMap::new(),
    };
    #[cfg(windows)]
    let spec = LaunchCommandSpec {
        program: PathBuf::from("ping"),
        args: vec!["-n".to_string(), "15".to_string(), "127.0.0.1".to_string()],
        working_dir: tmp.path().to_path_buf(),
        env: BTreeMap::new(),
    };

    let redactor: LogRedactorFn = Arc::new(|line: &str| line.to_string());
    let handle = launcher
        .spawn_process("inst_stop", None, &spec, vec![], redactor, hook.clone())
        .await
        .expect("spawn sleeping process");

    assert!(launcher.active_run_ids().await.contains(&handle.run_id));

    launcher
        .stop_run(&handle.run_id, Duration::from_millis(300))
        .await
        .expect("send graceful stop");

    let mut saw_exited = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline && !saw_exited {
        if let Ok(Ok(env)) = tokio::time::timeout(Duration::from_millis(200), rx.recv()).await {
            if env.topic == TOPIC_MC_PROCESS_STATE {
                let st: McProcessStateEvent =
                    serde_json::from_value(env.payload).expect("parse McProcessStateEvent");
                if st.run_id == handle.run_id && st.state == RunState::Exited {
                    saw_exited = true;
                }
            }
        }
    }

    assert!(saw_exited, "expected EXITED state after stop_run");
    assert!(launcher.active_run_ids().await.is_empty());

    let recorded = hook.events.lock().await.clone();
    assert_eq!(recorded.len(), 3);
    assert_eq!(recorded[0], "STARTING");
    assert!(recorded[1].starts_with("RUNNING:"));
    assert!(recorded[2].starts_with("EXITED:"));
}

#[test]
fn legacy_natives_flag_single_pass_substitution_and_ipv6_split_work() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let pool = SharedPool::from_data_root(tmp.path());

    // Regression A8① + A8③: legacy 1.12.2 manifest without `arguments`, player name containing
    // literal `${auth_access_token}`, and bare IPv6 `::1` quick-play server.
    let legacy_json = r#"{
        "id": "1.12.2",
        "mainClass": "net.minecraft.client.main.Main",
        "minecraftArguments": "--username ${auth_player_name} --accessToken ${auth_access_token}"
    }"#;
    let ver: VersionJson = serde_json::from_str(legacy_json).expect("parse 1.12.2");
    let inst = sample_instance("1.12.2", vec![], "::1");
    let mut tricky_auth = sample_auth();
    tricky_auth.username = "Player_${auth_access_token}".to_string();

    let cmd = build_launch_command(&LaunchBuildInput {
        instance: &inst,
        game_dir: tmp.path(),
        is_clone: false,
        java_path: PathBuf::from("/usr/bin/java"),
        pool: &pool,
        version: &ver,
        loader_patch: None,
        auth: &tricky_auth,
        host: HostPlatform::new(HostOs::Linux, TargetArch::X86_64),
        system_total_memory_mb: Some(8_192),
        quick_play_override: None,
    })
    .expect("build 1.12.2 command");

    assert!(
        cmd.args
            .iter()
            .any(|a| a.starts_with("-Djava.library.path=")),
        "legacy 1.12.2 must inject -Djava.library.path"
    );
    let user_idx = cmd
        .args
        .iter()
        .position(|a| a == "--username")
        .expect("--username flag");
    assert_eq!(
        cmd.args[user_idx + 1],
        "Player_${auth_access_token}",
        "single-pass substitute_vars must never expand placeholders inside replacement values"
    );

    let srv_idx = cmd
        .args
        .iter()
        .position(|a| a == "--server")
        .expect("--server flag");
    assert_eq!(cmd.args[srv_idx + 1], "::1");
    let port_idx = cmd
        .args
        .iter()
        .position(|a| a == "--port")
        .expect("--port flag");
    assert_eq!(cmd.args[port_idx + 1], "25565");

    assert_eq!(command::split_host_port("[::1]:25570"), ("::1", 25570));
    assert_eq!(command::split_host_port("[::1]"), ("::1", 25565));
    assert_eq!(command::split_host_port("::1"), ("::1", 25565));
}

#[cfg(unix)]
#[tokio::test]
async fn non_utf8_bytes_and_inherited_grandchild_fd_never_wedge_log_or_exit() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let bus = EventBus::default();
    let launcher = ProcessLauncher::new(bus);
    let hook = Arc::new(RecordingHook::new());

    // Emits invalid UTF-8 bytes (0xFF 0xFE) followed by a valid marker line, AND spawns a
    // background grandchild keeping stdout open for 10s after the main shell exits!
    let spec = LaunchCommandSpec {
        program: PathBuf::from("/bin/sh"),
        args: vec![
            "-c".to_string(),
            "printf 'gbk:\\377\\376:ok\\nAFTER_NON_UTF8_LINE\\n'; (sleep 0.6) & exit 0".to_string(),
        ],
        working_dir: tmp.path().to_path_buf(),
        env: BTreeMap::new(),
    };

    let redactor: LogRedactorFn = Arc::new(|line: &str| line.to_string());
    let started = tokio::time::Instant::now();
    let handle = launcher
        .spawn_process("inst_nonutf8", None, &spec, vec![], redactor, hook.clone())
        .await
        .expect("spawn non-utf8 + grandchild process");

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        if launcher.active_run_ids().await.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    assert!(
        launcher.active_run_ids().await.is_empty(),
        "grandchild holding stdout FD must not wedge active_runs (elapsed {:?})",
        started.elapsed()
    );
    assert!(started.elapsed() < Duration::from_millis(520));

    let log_text = std::fs::read_to_string(&handle.log_file).expect("read log");
    assert!(
        log_text.contains("AFTER_NON_UTF8_LINE"),
        "log reader must survive non-UTF-8 bytes, got: {log_text}"
    );
    let recorded = hook.events.lock().await.clone();
    assert_eq!(recorded.last().map(String::as_str), Some("EXITED:Some(0)"));
}

struct ActiveCheckOnExitHook {
    launcher: ProcessLauncher,
    was_active_during_on_exited: Mutex<Option<bool>>,
}

#[async_trait]
impl RunLifecycleHook for ActiveCheckOnExitHook {
    async fn on_starting(&self, _record: &ActiveRunRecord) -> DmcResult<()> {
        Ok(())
    }

    async fn on_running(
        &self,
        _run_id: &str,
        _pid: u32,
        _proc_start_time_ns: Option<i64>,
    ) -> DmcResult<()> {
        Ok(())
    }

    async fn on_exited(&self, run_id: &str, _exit_code: Option<i32>) -> DmcResult<()> {
        let still_in_active_map = self
            .launcher
            .active_run_ids()
            .await
            .iter()
            .any(|id| id == run_id);
        *self.was_active_during_on_exited.lock().await = Some(still_in_active_map);
        Ok(())
    }
}

#[tokio::test]
async fn oversized_64kib_line_redacts_straddling_secrets_and_on_exited_runs_before_active_removal()
{
    let tmp = tempfile::tempdir().expect("tempdir");
    let bus = EventBus::default();
    let mut rx = bus.subscribe();
    let launcher = ProcessLauncher::new(bus);

    let vault_secret = "vault_straddle_LEFT12345_RIGHT67890";
    let launch_token = "mctok_straddle_ALPHA11111_OMEGA99999";

    // Build two >64 KiB lines: Line 1 straddles `vault_secret` across byte 65,536; Line 2 straddles
    // `--accessToken {launch_token}` across byte 65,536; Line 3 is a normal clean line.
    let line1_pad = "P".repeat(65_520);
    let line2_pad = "R".repeat(65_520);
    let tail_pad = "Q".repeat(2048);
    let oversized_payload = format!(
        "{line1_pad} key={vault_secret} {tail_pad}\n{line2_pad} --accessToken {launch_token} {tail_pad}\nCLEAN_AFTER_OVERSIZED\n"
    );
    assert!(oversized_payload.find('\n').unwrap() > 65_536);

    let input_file = tmp.path().join("oversized_input.txt");
    std::fs::write(&input_file, oversized_payload.as_bytes()).expect("write oversized input");

    #[cfg(unix)]
    let spec = LaunchCommandSpec {
        program: PathBuf::from("/bin/cat"),
        args: vec![input_file.to_string_lossy().into_owned()],
        working_dir: tmp.path().to_path_buf(),
        env: BTreeMap::new(),
    };
    #[cfg(windows)]
    let spec = LaunchCommandSpec {
        program: PathBuf::from("cmd"),
        args: vec![
            "/C".to_string(),
            format!("type \"{}\"", input_file.display()),
        ],
        working_dir: tmp.path().to_path_buf(),
        env: BTreeMap::new(),
    };

    let hook = Arc::new(ActiveCheckOnExitHook {
        launcher: launcher.clone(),
        was_active_during_on_exited: Mutex::new(None),
    });
    let vault_secret_owned = vault_secret.to_string();
    let redactor: LogRedactorFn =
        Arc::new(move |line: &str| line.replace(&vault_secret_owned, "<REDACTED:secret>"));

    let handle = launcher
        .spawn_process(
            "inst_oversized",
            None,
            &spec,
            vec![launch_token.to_string()],
            redactor,
            hook.clone(),
        )
        .await
        .expect("spawn oversized log emitter");

    let mut batch_lines: Vec<String> = Vec::new();
    let mut saw_exited = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline && !saw_exited {
        if let Ok(Ok(env)) = tokio::time::timeout(Duration::from_millis(200), rx.recv()).await {
            if env.topic == TOPIC_MC_LOG_BATCH {
                let batch: McLogBatch =
                    serde_json::from_value(env.payload).expect("parse McLogBatch");
                if batch.run_id == handle.run_id {
                    batch_lines.extend(batch.lines);
                }
            } else if env.topic == TOPIC_MC_PROCESS_STATE {
                let st: McProcessStateEvent =
                    serde_json::from_value(env.payload).expect("parse McProcessStateEvent");
                if st.run_id == handle.run_id && st.state == RunState::Exited {
                    saw_exited = true;
                }
            }
        }
    }
    assert!(saw_exited, "expected EXITED event");
    assert!(launcher.active_run_ids().await.is_empty());

    // Fix #5a: `hook.on_exited` MUST run BEFORE `active_map.remove(&run_id)`!
    assert_eq!(
        *hook.was_active_during_on_exited.lock().await,
        Some(true),
        "run_id must still be present in active_map while hook.on_exited persists EXITED"
    );

    // Fix #2: Neither half of any straddling secret may appear in EventBus batches or log_file!
    let forbidden_fragments = [
        "LEFT12345",
        "RIGHT67890",
        "ALPHA11111",
        "OMEGA99999",
        vault_secret,
        launch_token,
    ];
    let joined_batches = batch_lines.join("\n");
    let persisted_log = std::fs::read_to_string(&handle.log_file).expect("read log file");

    for sink in [&joined_batches, &persisted_log] {
        for frag in forbidden_fragments {
            assert!(
                !sink.contains(frag),
                "straddling secret fragment `{frag}` leaked into log sink!"
            );
        }
        assert!(sink.contains("<REDACTED:oversized_line>"));
        assert!(sink.contains("CLEAN_AFTER_OVERSIZED"));
    }
}

struct StopOutcomeHook {
    outcome: Mutex<Option<(Option<i32>, bool)>>,
}

#[async_trait]
impl RunLifecycleHook for StopOutcomeHook {
    async fn on_starting(&self, _record: &ActiveRunRecord) -> DmcResult<()> {
        Ok(())
    }
    async fn on_running(&self, _run_id: &str, _pid: u32, _ns: Option<i64>) -> DmcResult<()> {
        Ok(())
    }
    async fn on_exited(&self, _run_id: &str, exit_code: Option<i32>) -> DmcResult<()> {
        *self.outcome.lock().await = Some((exit_code, false));
        Ok(())
    }
    async fn on_exited_with_stop(
        &self,
        _run_id: &str,
        exit_code: Option<i32>,
        stopped_by_user: bool,
    ) -> DmcResult<()> {
        *self.outcome.lock().await = Some((exit_code, stopped_by_user));
        Ok(())
    }
}

#[cfg(unix)]
#[tokio::test]
async fn exit_hook_distinguishes_natural_crash_from_user_stop() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let bus = EventBus::default();
    let launcher = ProcessLauncher::new(bus);
    let redactor: LogRedactorFn = Arc::new(|line: &str| line.to_string());

    let crash_hook = Arc::new(StopOutcomeHook {
        outcome: Mutex::new(None),
    });
    let crash_spec = LaunchCommandSpec {
        program: PathBuf::from("/bin/sh"),
        args: vec!["-c".into(), "exit 7".into()],
        working_dir: tmp.path().to_path_buf(),
        env: BTreeMap::new(),
    };
    launcher
        .spawn_process(
            "inst_crash",
            None,
            &crash_spec,
            vec![],
            redactor.clone(),
            crash_hook.clone(),
        )
        .await
        .expect("spawn crash");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline && crash_hook.outcome.lock().await.is_none() {
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert_eq!(*crash_hook.outcome.lock().await, Some((Some(7), false)));

    let stop_hook = Arc::new(StopOutcomeHook {
        outcome: Mutex::new(None),
    });
    let sleep_spec = LaunchCommandSpec {
        program: PathBuf::from("/bin/sleep"),
        args: vec!["15".into()],
        working_dir: tmp.path().to_path_buf(),
        env: BTreeMap::new(),
    };
    let handle = launcher
        .spawn_process(
            "inst_stop_flag",
            None,
            &sleep_spec,
            vec![],
            redactor,
            stop_hook.clone(),
        )
        .await
        .expect("spawn sleep");
    launcher
        .stop_run(&handle.run_id, Duration::from_millis(300))
        .await
        .expect("stop sleep");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline && stop_hook.outcome.lock().await.is_none() {
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    let (_, stopped) = stop_hook
        .outcome
        .lock()
        .await
        .expect("stop outcome recorded");
    assert!(stopped, "stop_run must pass stopped_by_user = true");
}

#[cfg(unix)]
#[tokio::test]
async fn fresh_app_stops_registered_child_and_persists_exit() {
    let (_temp, core, mut child) = detached_fixture(false).await;
    core.stop_run("detached").await.unwrap();
    let exit = child.wait().await.unwrap();
    assert!(!exit.success());
    let row = core.db().unwrap().get_run("detached").unwrap().unwrap();
    assert_eq!(row.state, RunState::Exited);
    assert!(row.stopped_by_user);
}

#[cfg(unix)]
#[tokio::test]
async fn fresh_app_never_signals_live_pid_with_mismatched_start_time() {
    let (_temp, core, mut child) = detached_fixture(true).await;
    assert_eq!(
        core.stop_run("detached").await.unwrap_err().code,
        crate::ErrorCode::ProcessNotFound
    );
    assert!(child.try_wait().unwrap().is_none());
    let row = core.db().unwrap().get_run("detached").unwrap().unwrap();
    assert_eq!(row.state, RunState::Exited);
    assert!(!row.stopped_by_user);
    child.kill().await.unwrap();
}

#[cfg(unix)]
async fn detached_fixture(
    mismatched: bool,
) -> (tempfile::TempDir, crate::AppCore, tokio::process::Child) {
    let temp = tempfile::tempdir().unwrap();
    let paths =
        crate::storage::FsPaths::from_roots(temp.path().join("app"), temp.path().join("data"));
    let core = crate::AppCore::open(paths).unwrap();
    let child = Command::new("sleep")
        .arg("30")
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let pid = child.id().unwrap();
    let start = query_proc_start_time_ns(pid).unwrap();
    let db = core.db().unwrap();
    db.insert_run_starting("detached", "mc", None).unwrap();
    let recorded = if mismatched {
        start - 5_000_000_000
    } else {
        start
    };
    db.mark_run_running("detached", pid, recorded).unwrap();
    (temp, core, child)
}

#[tokio::test]
async fn cancellation_after_starting_record_prevents_process_spawn() {
    let temp = tempfile::tempdir().unwrap();
    let cancel = tokio_util::sync::CancellationToken::new();
    let hook = Arc::new(RecordingHook {
        cancel_on_starting: Some(cancel.clone()),
        ..RecordingHook::new()
    });
    let manager = ProcessLauncher::new(EventBus::default());
    let spec = LaunchCommandSpec {
        program: temp.path().join("must-not-spawn"),
        working_dir: temp.path().to_owned(),
        args: Vec::new(),
        env: BTreeMap::new(),
    };
    let error = manager
        .launch_with_run_id(
            new_run_id(),
            "cancelled",
            None,
            &spec,
            Vec::new(),
            GameLogRedactor::Callback(Arc::new(str::to_owned)),
            hook.clone(),
            &cancel,
            || panic!("cancelled launch spawned a process"),
        )
        .await
        .unwrap_err();
    assert_eq!(error.code, crate::ErrorCode::Cancelled);
    assert_eq!(*hook.events.lock().await, ["STARTING", "EXITED:None"]);
}
