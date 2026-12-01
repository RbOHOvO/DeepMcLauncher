//! 通过五个真实出口检查凭据清洗和跨会话产物访问。

use std::{fs, path::PathBuf, sync::Arc, time::Duration};

use dmc_ai::diary::{DiaryEvent, ToolResultStatus};
use dmc_ai::llm::{build_chat_request, ChatTurn};
use dmc_ai::prompt::{HostSummary, Prompt};
use dmc_core::content::inspector::{BudgetedZipIndex, JarScanBudget};
use dmc_core::mc::LaunchCommandSpec;
use dmc_core::{AiProfileMeta, ReadOnlyZipIndex, ReasoningReplayPolicy};
use serde_json::json;
use tokio_util::sync::CancellationToken;

use super::{
    batch, call, read_session, scheduler, session, tool, Fixture, FrozenTools, TurnUndoTracker,
    INSTANCE,
};

pub(super) async fn verify() {
    let f = Fixture::new();
    let root = f.instance(INSTANCE).await;
    assert_local_endpoint_privacy(&f).await;
    let home = std::env::var(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).unwrap();
    let key = "m3-fixture-secret-7b665";
    let token = "m3-fixture-token-58ee9";
    f.core.redactor().register("api_key", key);
    let secrets = format!("http://user:p@ss@proxy:8080 {key} --accessToken {token} {home}/world");
    let verify_safe = |safe: &str| {
        for forbidden in ["user:p@ss@", key, token, &home] {
            assert!(!safe.contains(forbidden), "明文从脱敏出口泄露");
        }
        for marker in [
            "<REDACTED:proxy_auth>",
            "<REDACTED:api_key>",
            "<REDACTED:mc_token>",
            "<USER_HOME>",
        ] {
            assert!(safe.contains(marker), "缺少标记 {marker}，实际 {safe}");
        }
    };
    let spec = if cfg!(windows) {
        LaunchCommandSpec {
            program: PathBuf::from("cmd.exe"),
            args: vec!["/C".into(), format!("echo {secrets}")],
            working_dir: PathBuf::new(),
            env: Default::default(),
        }
    } else {
        LaunchCommandSpec {
            program: PathBuf::from("/bin/sh"),
            args: vec![
                "-c".into(),
                "printf '%s\\n' \"$1\"".into(),
                "test-log".into(),
                secrets.clone(),
            ],
            working_dir: PathBuf::new(),
            env: Default::default(),
        }
    };
    let mut logs = f.core.events().subscribe();
    let handle = f
        .core
        .launch_custom_command_for_instance(INSTANCE, None, &spec, Vec::new(), false)
        .await
        .unwrap();
    // Pass 2 attributes crash evidence by PID and the recorded run time.
    let native_log = format!("hs_err_pid{}.log", handle.pid);
    fs::create_dir_all(root.join("logs")).unwrap();
    fs::create_dir_all(root.join("crash-reports")).unwrap();
    for path in [
        "logs/latest.log",
        "crash-reports/crash-001.txt",
        &native_log,
    ] {
        fs::write(root.join(path), format!("{secrets}\n")).unwrap();
    }
    let log = tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let event = logs.recv().await.unwrap();
            if event.topic == "mc.log_batch" && event.payload["run_id"] == handle.run_id {
                break event.payload.clone();
            }
        }
    })
    .await
    .unwrap();
    verify_safe(&log.to_string());
    verify_safe(&fs::read_to_string(&handle.log_file).unwrap());

    fs::write(
        root.join("config/large.txt"),
        format!("{secrets}\n").repeat(350),
    )
    .unwrap();
    let workbench = dmc_ai::AiWorkbench::new(Arc::clone(&f.core));
    let sched = scheduler(&f.core);
    let id = "redacted";
    let mut s = session(&f.core, id);
    s.diary
        .append(&DiaryEvent::UserInput {
            turn_id: "scan".into(),
            text: secrets.clone(),
            attached_run_id: None,
            mode: None,
            images: Vec::new(),
            created_at: 1,
        })
        .unwrap();
    let mut tracker = TurnUndoTracker::new("scan");
    let out = batch(
        &sched,
        &mut s,
        id,
        "scan",
        &[call(
            0,
            "workspace.read",
            json!({"instance_id": INSTANCE, "rel_path": "config/large.txt", "limit_lines": 350}),
        )],
        &mut tracker,
        CancellationToken::new(),
    )
    .await;
    assert_eq!(tool(&out.results[0]).1, ToolResultStatus::Ok);
    let summary = tool(&out.results[0]).3;
    let artifact = summary["artifact_id"].as_str().unwrap();
    assert_eq!(summary["total_lines"], 350);
    verify_safe(&summary.to_string());
    let on_disk = f
        .core
        .paths()
        .unwrap()
        .data_root
        .join("cache/artifacts")
        .join(id)
        .join(format!("{artifact}.txt"));
    verify_safe(&fs::read_to_string(on_disk).unwrap());
    let mut page = call(
        0,
        "artifact.read",
        json!({"artifact_id": artifact, "offset_line": 5, "limit_lines": 2}),
    );
    page.id = "read_page".into();
    let allowed = batch(
        &sched,
        &mut s,
        id,
        "scan",
        std::slice::from_ref(&page),
        &mut tracker,
        CancellationToken::new(),
    )
    .await;
    assert_eq!(
        tool(&allowed.results[0]).3["lines"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    verify_safe(&tool(&allowed.results[0]).3.to_string());
    let mut other = session(&f.core, "other-session");
    let denied = batch(
        &sched,
        &mut other,
        "other-session",
        "scan",
        std::slice::from_ref(&page),
        &mut tracker,
        CancellationToken::new(),
    )
    .await;
    assert_eq!(
        tool(&denied.results[0]).3["error"]["code"],
        "SANDBOX_VIOLATION"
    );
    page.arguments["session_id"] = json!(id);
    page.id = "spoof_page".into();
    let rejected = batch(
        &sched,
        &mut other,
        "other-session",
        "scan",
        &[page],
        &mut tracker,
        CancellationToken::new(),
    )
    .await;
    assert_eq!(
        tool(&rejected.results[0]).3["error"]["code"],
        "INVALID_PARAMS"
    );
    assert!(workbench
        .open_or_create_session(
            &dmc_ai::diary::SessionScope::Instance {
                instance_id: INSTANCE.into(),
            },
            id
        )
        .is_err());

    verify_safe(&fs::read_to_string(s.diary.path()).unwrap());
    let prompt = Prompt::new(
        FrozenTools::build_default(),
        &HostSummary {
            os: "fixture".into(),
            chip: "fixture".into(),
            memory_mib: 8192,
        },
        None,
        Some(&secrets),
        f.core.redactor(),
    )
    .unwrap();
    let profile = AiProfileMeta {
        id: "mock".into(),
        name: "Mock".into(),
        base_url: "https://models.example.test/v1".into(),
        model_id: "fixture".into(),
        cred_key: String::new(),
        role: "primary".into(),
        context_window: 65_536,
        reasoning_replay_policy: ReasoningReplayPolicy::Omit,
        is_active: true,
    };
    let req = build_chat_request(
        &profile,
        &prompt,
        &ChatTurn {
            session_id: id,
            turn_id: "scan",
            diary_events: &read_session(s.diary.path()).unwrap(),
            goal_progress: Some(&secrets),
        },
        f.core.redactor(),
    )
    .unwrap();
    verify_safe(&req.body.to_string());

    let zip = f._temp.path().join("redacted.zip");
    let export = f
        .core
        .export_instance_crash_bundle(INSTANCE, Some(handle.run_id), Some(1), &zip)
        .await
        .unwrap();
    let index = BudgetedZipIndex::new(
        fs::File::open(&zip).unwrap(),
        JarScanBudget::new(Default::default()),
    )
    .unwrap();
    let native_entry = format!("crash_and_logs/{native_log}");
    let log_entries = [
        "crash_and_logs/game_log.txt",
        "crash_and_logs/logs/latest.log",
        "crash_and_logs/crash-reports/crash-001.txt",
        &native_entry,
    ];
    for name in log_entries {
        let text = index.read_entry_bytes(name, 64 * 1024).unwrap();
        verify_safe(std::str::from_utf8(&text).unwrap());
    }
    let other_entries = ["summary.txt", "mods_list.txt", "instance_safe.toml"];
    assert_eq!(export.file_count, log_entries.len() + other_entries.len());
    for name in other_entries {
        let text = index.read_entry_bytes(name, 64 * 1024).unwrap();
        let safe = std::str::from_utf8(&text).unwrap();
        assert!(["user:p@ss@", key, token, &home]
            .iter()
            .all(|secret| !safe.contains(secret)));
    }
}

async fn assert_local_endpoint_privacy(f: &Fixture) {
    use dmc_core::commands::{CommandDispatcher, DispatchChannel};
    use dmc_core::storage::{
        generate_api_token, read_api_endpoint, write_api_endpoint, ApiEndpointInfo,
    };

    let app = &f.core.paths().unwrap().app_dir;
    let info = ApiEndpointInfo {
        port: 32123,
        token: generate_api_token(),
        pid: std::process::id(),
        version: "fixture".into(),
    };
    let path = write_api_endpoint(app, &info).unwrap();
    assert_eq!(read_api_endpoint(app).unwrap(), Some(info));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    }
    #[cfg(not(unix))]
    assert!(path.is_file());
    let dispatcher = CommandDispatcher::new((*f.core).clone(), DispatchChannel::LocalHttpApi);
    for command in ["ai.approve", "approval.resolve", "ui.confirm_l3"] {
        let err = dispatcher
            .dispatch(
                dmc_core::CallRequest {
                    command: command.into(),
                    params: json!({}),
                    confirm_token: None,
                },
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert_eq!(err.code, dmc_core::ErrorCode::ApprovalDenied);
    }
}
