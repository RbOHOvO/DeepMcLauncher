//! 用真实子进程验证窗口探测、退出竞态与副本事件隔离。

use std::path::PathBuf;

use super::*;
use crate::{McLaunchStageEvent, TOPIC_MC_LAUNCH_STAGE};

async fn launch_and_collect(
    script: &str,
    clone_id: Option<&str>,
    ready_timeout: Duration,
    stop_on_ready: bool,
) -> Vec<LaunchStage> {
    let temp = tempfile::tempdir().unwrap();
    let events = EventBus::default();
    let mut rx = events.subscribe();
    let mut launcher = ProcessLauncher::new(events);
    launcher.window_ready_timeout = ready_timeout;
    let spec = LaunchCommandSpec {
        program: PathBuf::from("/bin/sh"),
        args: vec!["-c".into(), script.into()],
        working_dir: temp.path().to_owned(),
        env: BTreeMap::new(),
    };
    let handle = launcher
        .spawn_process(
            "inst_stages",
            clone_id,
            &spec,
            vec![],
            Arc::new(str::to_owned),
            Arc::new(NoopRunLifecycleHook),
        )
        .await
        .unwrap();

    let mut stages = Vec::new();
    let mut running = false;
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let env = rx.recv().await.unwrap();
            match env.topic.as_str() {
                TOPIC_MC_LAUNCH_STAGE => {
                    let payload: McLaunchStageEvent =
                        serde_json::from_value(env.payload.clone()).unwrap();
                    assert_eq!(payload.instance_id, handle.instance_id);
                    assert_eq!(payload.run_id.as_deref(), Some(handle.run_id.as_str()));
                    assert_eq!(running, payload.stage != LaunchStage::Spawn);
                    if payload.stage == LaunchStage::WindowReady {
                        assert_eq!(payload.progress, 100);
                        assert_eq!(payload.label_zh, "游戏窗口已就绪");
                        if stop_on_ready {
                            launcher
                                .stop_run(&handle.run_id, Duration::from_millis(100))
                                .await
                                .unwrap();
                        }
                    }
                    stages.push(payload.stage);
                }
                TOPIC_MC_PROCESS_STATE => {
                    let payload: McProcessStateEvent =
                        serde_json::from_value(env.payload.clone()).unwrap();
                    if payload.state == RunState::Exited {
                        break;
                    }
                    running = payload.state == RunState::Running;
                }
                _ => {}
            }
        }
    })
    .await
    .unwrap();
    assert!(rx.try_recv().is_err(), "退出后不再发布阶段事件");
    stages
}

#[tokio::test]
async fn matching_stdout_and_stderr_publish_window_ready_once() {
    let stages = launch_and_collect(
        "echo 'Backend library: LWJGL'; echo 'SOUND ENGINE STARTED' >&2; exec sleep 0.3",
        None,
        Duration::from_secs(25),
        false,
    )
    .await;
    assert_eq!(
        stages,
        [
            LaunchStage::Spawn,
            LaunchStage::Loading,
            LaunchStage::WindowReady
        ]
    );
}

#[tokio::test]
async fn live_process_gets_window_ready_at_fallback_deadline() {
    let stages = launch_and_collect("exec sleep 10", None, Duration::from_millis(20), true).await;
    assert_eq!(
        stages,
        [
            LaunchStage::Spawn,
            LaunchStage::Loading,
            LaunchStage::WindowReady
        ]
    );
}

#[tokio::test]
async fn exited_process_never_gets_ready_from_fallback_or_late_log() {
    let stages = launch_and_collect(
        "(sleep 0.15; echo 'Sound engine started') & exit 9",
        None,
        Duration::from_millis(100),
        false,
    )
    .await;
    assert_eq!(stages, [LaunchStage::Spawn, LaunchStage::Loading]);
}

#[tokio::test]
async fn clone_process_never_publishes_launch_stages() {
    let stages = launch_and_collect(
        "echo 'OpenAL initialized' >&2; exec sleep 0.1",
        Some("clone_trial"),
        Duration::from_millis(20),
        false,
    )
    .await;
    assert!(stages.is_empty());
}
