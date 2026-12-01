//! 从正式 `mc.launch` 命令离线验证七个阶段的顺序与 JSON 契约。

use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;

use super::{call, create, fixture, Approval, DispatchChannel, L3Decision};
use crate::mc::SharedPool;
use crate::{JavaMode, TOPIC_MC_LAUNCH_STAGE};

#[tokio::test]
async fn formal_launch_publishes_all_stages_with_the_expected_payloads() {
    let (temp, dispatcher) = fixture(DispatchChannel::DesktopUi);
    create(&dispatcher).await;
    call(
        &dispatcher,
        "auth.create_offline",
        json!({"username": "StageTester", "set_as_default": true}),
    )
    .await
    .unwrap();
    let core = dispatcher.core();
    let java = temp.path().join("test-java.sh");
    std::fs::write(
        &java,
        "#!/bin/sh\necho 'OpenAL initialized' >&2\nexec sleep 10\n",
    )
    .unwrap();
    std::fs::set_permissions(&java, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut instance = core.load_instance("sample").unwrap();
    instance.runtime.java_mode = JavaMode::Custom;
    instance.runtime.java_path = java.to_string_lossy().into_owned();
    core.save_instance(&mut instance).await.unwrap();

    let pool = SharedPool::from_data_root(&core.paths().unwrap().data_root);
    let metadata = pool.version_json_path("1.21.1").unwrap();
    std::fs::create_dir_all(metadata.parent().unwrap()).unwrap();
    std::fs::write(
        metadata,
        json!({"id": "1.21.1", "mainClass": "net.minecraft.client.main.Main"}).to_string(),
    )
    .unwrap();
    std::fs::write(pool.client_jar_path("1.21.1").unwrap(), b"test client").unwrap();

    let mut events = core.events().subscribe();
    let desktop = dispatcher.with_l3_approval_handler(Arc::new(Approval {
        decision: L3Decision::Approved,
        requests: Default::default(),
    }));
    let result = call(&desktop, "mc.launch", json!({"instance_id": "sample"}))
        .await
        .unwrap();
    let run_id = result["run_id"].as_str().unwrap();
    let expected = [
        ("auth", 15, "正在核验账号凭据…"),
        ("java", 30, "正在匹配 Java 运行时…"),
        ("verify_files", 48, "正在校验核心与依赖文件…"),
        ("natives", 68, "正在准备原生库…"),
        ("spawn", 82, "正在拉起游戏进程…"),
        ("loading", 90, "游戏初始化中，等待窗口就绪…"),
        ("window_ready", 100, "游戏窗口已就绪"),
    ];
    tokio::time::timeout(Duration::from_secs(5), async {
        for (index, (stage, progress, label)) in expected.into_iter().enumerate() {
            let frame = loop {
                let frame = events.recv().await.unwrap();
                if frame.topic == TOPIC_MC_LAUNCH_STAGE {
                    break frame;
                }
            };
            let mut payload = json!({
                "instance_id": "sample", "stage": stage, "progress": progress, "label_zh": label,
            });
            if index >= 3 {
                payload["run_id"] = json!(run_id);
            }
            assert_eq!(frame.payload, payload);
        }
    })
    .await
    .unwrap();
    call(&desktop, "mc.stop", json!({"run_id": run_id}))
        .await
        .unwrap();
}

#[tokio::test]
async fn failed_launch_preparation_closes_announced_attempt() {
    let (_temp, dispatcher) = fixture(DispatchChannel::DesktopUi);
    create(&dispatcher).await;
    let core = dispatcher.core();
    let mut events = core.events().subscribe();
    let request: crate::LaunchRequest =
        serde_json::from_value(json!({"instance_id":"sample"})).unwrap();
    let version = serde_json::from_value(json!({"id":"1.21.1","mainClass":"Main"})).unwrap();
    assert!(core
        .launch_instance(
            &request,
            &version,
            None,
            tokio_util::sync::CancellationToken::new()
        )
        .await
        .is_err());
    let mut stages = Vec::new();
    while let Ok(event) = events.try_recv() {
        if event.topic == TOPIC_MC_LAUNCH_STAGE {
            if event.payload["stage"] == "failed" {
                assert_eq!(event.payload["failed"], true);
            }
            stages.push(event.payload["stage"].as_str().unwrap().to_owned());
        }
    }
    assert_eq!(stages.first().map(String::as_str), Some("auth"));
    assert_eq!(stages.last().map(String::as_str), Some("failed"));
}
