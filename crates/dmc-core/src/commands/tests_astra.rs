//! Astra 评审问题（P0-1/P0-2/P0-6、P1-2/P1-4/P1-5/P1-8/P1-9/P1-28、P2-Core/P2-FE#20、Perf-2）回归测试集。

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::{http::StatusCode, routing::get, Json, Router};
use serde_json::json;
use sha1::{Digest as Sha1Digest, Sha1};
use sha2::Sha256;
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

use super::handlers_install::rollback_failed_import;
use super::path_utils::{expand_host_path_with, resolve_external_mc_dir};
use super::{call, create, fixture, request, Approval, BlockingApproval};
use crate::commands::{export_command_schemas, CommandDispatcher, DispatchChannel, L3Decision};
use crate::events::{TaskProgressBatch, TOPIC_TASK_PROGRESS_BATCH};
use crate::mc::{query_proc_start_time_ns, SharedPool};
use crate::net::BmclapiMirror;
use crate::types::{JavaMode, LoaderKind};
use crate::{DmcError, ErrorCode};

fn build_test_mrpack(path: &Path, name: &str) {
    let file = std::fs::File::create(path).unwrap();
    let mut zip = zip::ZipWriter::new(file);
    let opts = zip::write::SimpleFileOptions::default();
    zip.start_file("modrinth.index.json", opts).unwrap();
    zip.write_all(
        json!({
            "formatVersion": 1,
            "game": "minecraft",
            "versionId": "1.0.0",
            "name": name,
            "dependencies": { "minecraft": "1.21.1" },
            "files": []
        })
        .to_string()
        .as_bytes(),
    )
    .unwrap();
    zip.start_file("overrides/options.txt", opts).unwrap();
    zip.write_all(b"gamma:1.0\n").unwrap();
    zip.finish().unwrap();
}

#[tokio::test]
async fn p0_2_dropped_modpack_enforces_desktop_channel_and_standard_l3_approval() {
    let (tmp, cli) = fixture(DispatchChannel::OfflineCli);
    let core = cli.core().clone();
    let pack = tmp.path().join("dropped.mrpack");
    build_test_mrpack(&pack, "DroppedPack");

    // 1. OfflineCli & LocalHttpApi must reject dropped modpack entrypoint with ApprovalDenied.
    assert_eq!(
        cli.import_os_dropped_modpack(pack.clone(), None, false, CancellationToken::new())
            .await
            .unwrap_err()
            .code,
        ErrorCode::ApprovalDenied
    );
    let http_disp = CommandDispatcher::new(core.clone(), DispatchChannel::LocalHttpApi)
        .with_l3_approval_handler(Arc::new(Approval {
            decision: L3Decision::Approved,
            requests: Mutex::new(Vec::new()),
        }));
    assert_eq!(
        http_disp
            .import_os_dropped_modpack(pack.clone(), None, false, CancellationToken::new())
            .await
            .unwrap_err()
            .code,
        ErrorCode::ApprovalDenied
    );

    // 2. DesktopUi without L3 handler must return GuiNotConnected.
    let headless_desktop = CommandDispatcher::new(core.clone(), DispatchChannel::DesktopUi);
    assert_eq!(
        headless_desktop
            .import_os_dropped_modpack(pack.clone(), None, false, CancellationToken::new())
            .await
            .unwrap_err()
            .code,
        ErrorCode::GuiNotConnected
    );

    // 3. DesktopUi with Denied / Timeout must block import and leave 0 instances.
    for (decision, expected_code) in [
        (L3Decision::Denied, ErrorCode::ApprovalDenied),
        (L3Decision::Timeout, ErrorCode::ApprovalTimeout),
    ] {
        let disp = CommandDispatcher::new(core.clone(), DispatchChannel::DesktopUi)
            .with_l3_approval_handler(Arc::new(Approval {
                decision,
                requests: Mutex::new(Vec::new()),
            }));
        assert_eq!(
            disp.import_os_dropped_modpack(pack.clone(), None, false, CancellationToken::new())
                .await
                .unwrap_err()
                .code,
            expected_code
        );
        assert!(core.list_instances().unwrap().is_empty());
    }

    // 4. DesktopUi with Approved records 60s L3 request and imports cleanly.
    let approval = Arc::new(Approval {
        decision: L3Decision::Approved,
        requests: Mutex::new(Vec::new()),
    });
    let desktop = CommandDispatcher::new(core.clone(), DispatchChannel::DesktopUi)
        .with_l3_approval_handler(approval.clone());
    let report = desktop
        .import_os_dropped_modpack_with_display(
            pack,
            Path::new("/Users/player/Downloads/OriginalPack.mrpack"),
            Some("拖放整合包".into()),
            false,
            CancellationToken::new(),
            Some("call-drop-1"),
        )
        .await
        .unwrap();
    assert_eq!(report.name, "拖放整合包");
    let reqs = approval.requests.lock().unwrap();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].fixed_timeout_secs, 60);
    assert_eq!(reqs[0].command, "instance.import");
    assert_eq!(
        reqs[0].target_summary,
        "/Users/player/Downloads/OriginalPack.mrpack"
    );
}

#[tokio::test]
async fn p1_2_change_loader_conditional_rollback_preserves_concurrent_update_and_reports_errors() {
    let (_tmp, dispatcher) = fixture(DispatchChannel::DesktopUi);
    create(&dispatcher).await;
    let core = dispatcher.core().clone();

    // Disable all mirrors so `mc_install_instance_with_label` deterministically fails.
    core.set_mirror_enabled("bmclapi", false).await.unwrap();
    core.set_mirror_enabled("mojang", false).await.unwrap();

    // 1. Without concurrent modification: install failure conditionally rolls back loader to vanilla.
    let err = call(
        &dispatcher,
        "mc.change_loader",
        json!({
            "instance_id": "sample",
            "loader": "fabric",
            "loader_version": "0.16.10",
            "install_core": true
        }),
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, ErrorCode::PausedNoMirror);
    assert_eq!(err.rolled_back, Some(true));
    let after_rollback = core.load_instance("sample").unwrap();
    assert_eq!(after_rollback.game.loader, LoaderKind::Vanilla);

    // 2. Simulate concurrent `instance.update` occurring while `mc.change_loader` is installing:
    //    Re-enable a slow local mirror for manifest so we can mutate `instance.toml` mid-flight, then return 500.
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let e_srv = Arc::clone(&entered);
    let r_srv = Arc::clone(&release);
    let app = Router::new().fallback(move || {
        let e = Arc::clone(&e_srv);
        let r = Arc::clone(&r_srv);
        async move {
            e.notify_one();
            r.notified().await;
            StatusCode::INTERNAL_SERVER_ERROR
        }
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    core.mirrors().register_with_priority(
        Arc::new(BmclapiMirror::new(100, 4).with_base_url(&base_url)),
        true,
        Some(100),
    );

    let d_change = dispatcher.clone();
    let change_task = tokio::spawn(async move {
        call(
            &d_change,
            "mc.change_loader",
            json!({
                "instance_id": "sample",
                "loader": "fabric",
                "loader_version": "0.16.10",
                "install_core": true
            }),
        )
        .await
    });

    entered.notified().await;
    // Concurrent `instance.update` commits a new user choice while install is in flight!
    call(
        &dispatcher,
        "instance.update",
        json!({
            "instance_id": "sample",
            "name": "Concurrent User Choice",
            "game": {
                "mc_version": "1.21.1",
                "loader": "quilt",
                "loader_version": "0.27.0"
            }
        }),
    )
    .await
    .unwrap();
    release.notify_waiters();

    let conflict_err = change_task.await.unwrap().unwrap_err();
    assert_eq!(conflict_err.rolled_back, Some(false));
    assert_eq!(conflict_err.code, ErrorCode::CloneBaseConflict);
    assert!(
        conflict_err.message.contains("前置快照 ID："),
        "conflict error must include pre_snapshot_id: {}",
        conflict_err.message
    );
    let preserved = core.load_instance("sample").unwrap();
    assert_eq!(preserved.name, "Concurrent User Choice");
    assert_eq!(preserved.game.loader, LoaderKind::Quilt);
    assert_eq!(preserved.game.loader_version, "0.27.0");

    // 3. Rollback failure itself must be surfaced (never silently swallowed).
    let entered2 = Arc::new(Notify::new());
    let release2 = Arc::new(Notify::new());
    let e2 = Arc::clone(&entered2);
    let r2 = Arc::clone(&release2);
    let app2 = Router::new().fallback(move || {
        let e = Arc::clone(&e2);
        let r = Arc::clone(&r2);
        async move {
            e.notify_one();
            r.notified().await;
            StatusCode::INTERNAL_SERVER_ERROR
        }
    });
    let listener2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base2 = format!("http://{}", listener2.local_addr().unwrap());
    let server2 = tokio::spawn(async move {
        let _ = axum::serve(listener2, app2).await;
    });
    core.mirrors().register_with_priority(
        Arc::new(BmclapiMirror::new(100, 4).with_base_url(&base2)),
        true,
        Some(100),
    );
    core.meta_cache()
        .invalidate_mirror_and_network(core.db_opt());

    let d_change2 = dispatcher.clone();
    let change_task2 = tokio::spawn(async move {
        call(
            &d_change2,
            "mc.change_loader",
            json!({
                "instance_id": "sample",
                "loader": "fabric",
                "loader_version": "0.16.12",
                "install_core": true
            }),
        )
        .await
    });
    entered2.notified().await;
    // Plant an unresolved STARTING run so the rollback write hits InstanceBusy!
    core.db()
        .unwrap()
        .insert_run_starting("run_block_rb", "sample", None)
        .unwrap();
    release2.notify_waiters();

    let rb_failed = change_task2.await.unwrap().unwrap_err();
    assert_eq!(rb_failed.rolled_back, Some(false));
    assert!(
        rb_failed.message.contains("自动回滚加载器配置失败")
            && rb_failed.message.contains("前置快照 ID："),
        "rollback failure must be attached to error: {}",
        rb_failed.message
    );
    core.db().unwrap().mark_run_exited("run_block_rb").unwrap();
    server.abort();
    server2.abort();
}

#[tokio::test]
async fn failed_import_with_active_run_preserves_instance_and_surfaces_cleanup_error() {
    let (_tmp, dispatcher) = fixture(DispatchChannel::DesktopUi);
    create(&dispatcher).await;
    let core = dispatcher.core();
    let identity = core.capture_instance_identity("sample").unwrap();
    core.db()
        .unwrap()
        .insert_run_starting("run_block_cleanup", "sample", None)
        .unwrap();
    let combined = rollback_failed_import(
        core,
        "sample",
        identity,
        DmcError::network("download interrupted"),
    )
    .await;
    assert_eq!(combined.code, ErrorCode::NetworkError);
    assert!(combined.message.contains("download interrupted"));
    assert!(combined.hint.unwrap().contains("sample"));
    assert!(core.load_instance("sample").is_ok());
    assert!(core
        .db()
        .unwrap()
        .get("core:import_cleanup_tombstones:v2")
        .unwrap()
        .is_none());
}

#[cfg(unix)]
#[tokio::test]
async fn failed_import_restarts_only_clean_matching_root_tombstone_and_nonce() {
    use std::os::unix::fs::symlink;
    let (tmp, dispatcher) = fixture(DispatchChannel::DesktopUi);
    create(&dispatcher).await;
    let core = dispatcher.core();
    let config = core.load_instance("sample").unwrap();
    let paths = core.paths().unwrap().clone();
    let instances = paths.instances_dir();
    let sentinel = tmp.path().join("sentinel");
    std::fs::write(&sentinel, "keep").unwrap();
    // Refusal to traverse a link interrupts cleanup after the private rename.
    symlink(&sentinel, instances.join("sample/linked")).unwrap();
    let identity = core.capture_instance_identity("sample").unwrap();
    let err =
        rollback_failed_import(core, "sample", identity, DmcError::network("interrupted")).await;
    assert!(err.message.contains("清理残留半成品版本"));
    assert!(!instances.join("sample").exists());
    let tomb = std::fs::read_dir(&instances)
        .unwrap()
        .flatten()
        .find(|e| {
            e.file_name()
                .to_str()
                .unwrap()
                .starts_with(".cleanup-tombstone-")
        })
        .unwrap()
        .path();
    let marker = tomb.join(".cleanup-nonce");
    let nonce = std::fs::read(&marker).unwrap();
    std::fs::remove_file(tomb.join("linked")).unwrap();
    assert_eq!(std::fs::read_to_string(&sentinel).unwrap(), "keep");
    drop(dispatcher);

    let other_paths =
        crate::storage::FsPaths::from_roots(&paths.app_dir, tmp.path().join("other-data"));
    let other = crate::AppCore::open(other_paths.clone()).unwrap();
    other.create_instance(&config).await.unwrap();
    let other_tomb = other_paths.instances_dir().join(tomb.file_name().unwrap());
    std::fs::create_dir(&other_tomb).unwrap();
    std::fs::write(other_tomb.join(".cleanup-nonce"), &nonce).unwrap();
    drop(other);
    let other = crate::AppCore::open(other_paths).unwrap();
    assert_eq!(other.load_instance("sample").unwrap(), config);
    assert!(other_tomb.exists());
    drop(other);

    std::fs::write(&marker, "wrong nonce").unwrap();
    drop(crate::AppCore::open(paths.clone()).unwrap());
    assert!(tomb.exists());
    std::fs::remove_file(&marker).unwrap();
    drop(crate::AppCore::open(paths.clone()).unwrap());
    assert!(tomb.exists());
    std::fs::write(&marker, nonce).unwrap();
    drop(crate::AppCore::open(paths).unwrap());
    assert!(!tomb.exists());
}

#[tokio::test]
async fn p1_9_check_update_defers_for_reconciled_detached_jvm_and_unresolved_starting() {
    let app = Router::new().route(
        "/feed.json",
        get(|| async {
            Json(json!({
                "version": "99.1.0",
                "published_at": "2026-11-28T00:00:00Z",
                "assets": []
            }))
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let feed_url = format!("http://{}/feed.json", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let (_tmp, dispatcher) = fixture(DispatchChannel::DesktopUi);
    create(&dispatcher).await;
    let db = dispatcher.core().db().unwrap().clone();

    // 1. Unresolved STARTING row in SQLite (empty ProcessManager memory map) must defer update!
    db.insert_run_starting("run_detached_starting", "sample", None)
        .unwrap();
    let res_starting = call(
        &dispatcher,
        "app.check_update",
        json!({ "feed_url": &feed_url }),
    )
    .await
    .unwrap();
    assert_eq!(res_starting["deferred_by_running_game"], true);
    db.mark_run_exited("run_detached_starting").unwrap();

    // 2. Surviving detached OS process in SQLite (using current test runner PID + real start_ns) must defer update!
    let self_pid = std::process::id();
    if let Some(start_ns) = query_proc_start_time_ns(self_pid) {
        db.insert_run_starting("run_detached_alive", "sample", None)
            .unwrap();
        db.mark_run_running("run_detached_alive", self_pid, start_ns)
            .unwrap();
        assert!(dispatcher
            .core()
            .process_manager()
            .active_run_ids()
            .await
            .is_empty());

        let res_alive = call(
            &dispatcher,
            "app.check_update",
            json!({ "feed_url": &feed_url }),
        )
        .await
        .unwrap();
        assert_eq!(res_alive["deferred_by_running_game"], true);

        db.mark_run_exited("run_detached_alive").unwrap();
    }

    // 3. Once exited, deferred_by_running_game returns false.
    let res_idle = call(
        &dispatcher,
        "app.check_update",
        json!({ "feed_url": &feed_url }),
    )
    .await
    .unwrap();
    assert_eq!(res_idle["deferred_by_running_game"], false);
    server.abort();
}

#[tokio::test]
async fn p1_28_path_utils_expands_windows_env_vars_and_default_sentinel_enforces_l3() {
    let fake_home = PathBuf::from("/tmp/dmc_fake_home");
    let fake_user = PathBuf::from("/tmp/dmc_fake_user");
    let fake_appdata = PathBuf::from("/tmp/dmc_fake_roaming");

    let expand = |raw: &str| {
        expand_host_path_with(
            Path::new(raw),
            || Some(fake_home.clone()),
            || Some(fake_user.clone()),
            || Some(fake_appdata.clone()),
        )
        .unwrap()
    };

    assert_eq!(
        expand(r"%APPDATA%\.minecraft"),
        fake_appdata.join(".minecraft")
    );
    assert_eq!(
        expand("%appdata%/PrismLauncher/instances"),
        fake_appdata.join("PrismLauncher").join("instances")
    );
    assert_eq!(
        expand(r"%USERPROFILE%\Desktop\pack.mrpack"),
        fake_user.join("Desktop").join("pack.mrpack")
    );
    assert_eq!(expand("~/saves"), fake_home.join("saves"));

    let resolved_default = resolve_external_mc_dir(Path::new("__default__")).unwrap();
    assert!(resolved_default.is_absolute());

    // `__default__` sentinel in `instance.scan_external_mc` must still go through L3 approval!
    let (_tmp, cli) = fixture(DispatchChannel::OfflineCli);
    assert_eq!(
        call(
            &cli,
            "instance.scan_external_mc",
            json!({ "mc_dir": "__default__" }),
        )
        .await
        .unwrap_err()
        .code,
        ErrorCode::GuiNotConnected
    );
}

#[tokio::test]
async fn p2_core_collision_free_json_redaction_inv02_copy_and_call_id_progress() {
    // 1. P2-FE#20: Schema and external MC import must use「创建独立版本」, zero「创建独立实例」.
    let schemas = export_command_schemas(None).unwrap();
    let serialized_schemas = serde_json::to_string(&schemas).unwrap();
    assert!(serialized_schemas.contains("创建独立版本"));
    assert!(!serialized_schemas.contains("创建独立实例"));

    // 2. P2-Core: Distinct secret object keys colliding on `<REDACTED:secret>` must NOT drop fields.
    let (tmp, dispatcher) = fixture(DispatchChannel::DesktopUi);
    let sec_a = "secret_key_alpha_991122";
    let sec_b = "secret_key_bravo_883344";
    dispatcher.core().redactor().register("secret", sec_a);
    dispatcher.core().redactor().register("secret", sec_b);

    let raw_val = json!({"before_fingerprints": {
        sec_a: "value_one",
        sec_b: "value_two",
        "plain": "ok"
    }});
    let redacted = super::redact_value(dispatcher.core().redactor(), raw_val);
    let obj = redacted["before_fingerprints"].as_object().unwrap();
    assert_eq!(
        obj.len(),
        3,
        "colliding redacted keys must not overwrite each other: {obj:?}"
    );
    assert!(obj.contains_key("<REDACTED:secret>"));
    assert!(obj.contains_key("<REDACTED:secret>#2"));

    // 3. Perf-2: `dispatch_with_call_id` propagates `call_id` into `TaskProgressItem`.
    create(&dispatcher).await;
    let desktop = dispatcher.with_l3_approval_handler(Arc::new(Approval {
        decision: L3Decision::Approved,
        requests: Mutex::new(Vec::new()),
    }));
    let root = desktop.core().instance_dir("sample").unwrap();
    std::fs::write(root.join("mods/demo.jar"), b"jar-bytes").unwrap();
    let out_pack = tmp.path().join("exported.mrpack");
    let mut rx = desktop.core().events().subscribe();

    desktop
        .dispatch_with_call_id(
            request(
                "instance.export",
                json!({
                    "instance_id": "sample",
                    "format": "mrpack",
                    "output_path": out_pack
                }),
            ),
            CancellationToken::new(),
            Some("call-export-777"),
        )
        .await
        .unwrap();

    let mut saw_call_id = false;
    while let Ok(Ok(env)) = tokio::time::timeout(Duration::from_millis(50), rx.recv()).await {
        if env.topic == TOPIC_TASK_PROGRESS_BATCH {
            let batch: TaskProgressBatch = serde_json::from_value(env.payload.clone()).unwrap();
            if batch
                .tasks
                .iter()
                .any(|t| t.call_id.as_deref() == Some("call-export-777"))
            {
                saw_call_id = true;
                break;
            }
        }
    }
    assert!(
        saw_call_id,
        "TaskProgressItem must carry dispatched call_id"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn p0_1_p0_6_p1_4_p1_5_installer_digest_custom_java_l3_and_corrupted_processor_repair() {
    use std::os::unix::fs::PermissionsExt;

    let (tmp, cli) = fixture(DispatchChannel::OfflineCli);
    let core = cli.core().clone();
    let pool = SharedPool::from_data_root(&core.paths().unwrap().data_root);

    // Prepare fake processor output payload & expected SHA-1.
    let expected_out_bytes = b"PATCHED_CLIENT_SRG_OUTPUT_V1";
    let expected_out_sha1 = hex::encode(Sha1::digest(expected_out_bytes));
    let out_coord = "net.neoforged:patched-client:21.1.99";
    let out_rel = "net/neoforged/patched-client/21.1.99/patched-client-21.1.99.jar";
    let proc_coord = "net.neoforged:tiny-processor:1.0.0";
    let proc_rel = "net/neoforged/tiny-processor/1.0.0/tiny-processor-1.0.0.jar";

    // Build embedded processor JAR with valid META-INF/MANIFEST.MF Main-Class.
    let proc_jar_bytes = {
        let mut cursor = std::io::Cursor::new(Vec::new());
        let mut zip = zip::ZipWriter::new(&mut cursor);
        let opts = zip::write::SimpleFileOptions::default();
        zip.start_file("META-INF/MANIFEST.MF", opts).unwrap();
        zip.write_all(b"Manifest-Version: 1.0\nMain-Class: dev.dmc.TinyProc\n\n")
            .unwrap();
        zip.finish().unwrap();
        cursor.into_inner()
    };

    // Build NeoForge installer JAR containing version.json, install_profile.json, and maven/ processor JAR.
    let installer_bytes = {
        let mut cursor = std::io::Cursor::new(Vec::new());
        let mut zip = zip::ZipWriter::new(&mut cursor);
        let opts = zip::write::SimpleFileOptions::default();
        zip.start_file("version.json", opts).unwrap();
        zip.write_all(
            serde_json::to_vec(&json!({
                "id": "neoforge-21.1.99",
                "inheritsFrom": "1.21.1",
                "mainClass": "cpw.mods.bootstraplauncher.BootstrapLauncher",
                "libraries": []
            }))
            .unwrap()
            .as_slice(),
        )
        .unwrap();
        zip.start_file("install_profile.json", opts).unwrap();
        zip.write_all(
            serde_json::to_vec(&json!({
                "spec": 1,
                "version": "neoforge-21.1.99",
                "minecraft": "1.21.1",
                "data": {
                    "OUT_SHA": { "client": format!("'{expected_out_sha1}'"), "server": "''" }
                },
                "libraries": [],
                "processors": [{
                    "sides": ["client"],
                    "jar": proc_coord,
                    "classpath": [],
                    "args": ["--out", format!("[{out_coord}]")],
                    "outputs": {
                        format!("[{out_coord}]"): "{OUT_SHA}"
                    }
                }]
            }))
            .unwrap()
            .as_slice(),
        )
        .unwrap();
        zip.start_file(format!("maven/{proc_rel}"), opts).unwrap();
        zip.write_all(&proc_jar_bytes).unwrap();
        zip.finish().unwrap();
        cursor.into_inner()
    };
    let installer_sha256 = hex::encode(Sha256::digest(&installer_bytes));

    // Plant cached vanilla 1.21.1 version.json & client.jar so no Mojang manifest fetch is needed.
    let client_bytes = b"DUMMY_MINECRAFT_CLIENT_JAR".to_vec();
    let client_sha1 = hex::encode(Sha1::digest(&client_bytes));
    let vjson_path = pool.version_json_path("1.21.1").unwrap();
    std::fs::create_dir_all(vjson_path.parent().unwrap()).unwrap();
    std::fs::write(
        &vjson_path,
        serde_json::to_vec(&json!({
            "id": "1.21.1",
            "mainClass": "net.minecraft.client.main.Main",
            "javaVersion": { "component": "java-runtime-delta", "majorVersion": 21 },
            "downloads": {
                "client": {
                    "url": "https://example.invalid/client.jar",
                    "sha1": client_sha1,
                    "size": client_bytes.len()
                }
            },
            "libraries": []
        }))
        .unwrap(),
    )
    .unwrap();
    let client_path = pool.client_jar_path("1.21.1").unwrap();
    std::fs::create_dir_all(client_path.parent().unwrap()).unwrap();
    std::fs::write(&client_path, &client_bytes).unwrap();

    // Fake custom Java script that writes `PATCHED_CLIENT_SRG_OUTPUT_V1` to the `--out <path>` argument and records execution count.
    let marker_count_file = tmp.path().join("custom_java_runs.txt");
    let custom_java = tmp.path().join("custom-java.sh");
    std::fs::write(
        &custom_java,
        format!(
            "#!/bin/sh\necho run >> '{}'\nprev=\"\"\nfor arg in \"$@\"; do\n  if [ \"$prev\" = \"--out\" ]; then\n    mkdir -p \"$(dirname \"$arg\")\"\n    printf 'PATCHED_CLIENT_SRG_OUTPUT_V1' > \"$arg\"\n  fi\n  prev=\"$arg\"\ndone\n",
            marker_count_file.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&custom_java, std::fs::Permissions::from_mode(0o755)).unwrap();

    // Create NeoForge instance with JavaMode::Custom.
    call(
        &cli,
        "instance.create",
        json!({
            "id": "neo_inst",
            "name": "NeoCustomJava",
            "mc_version": "1.21.1",
            "loader": "neoforge",
            "loader_version": "21.1.99"
        }),
    )
    .await
    .unwrap();
    let mut cfg = core.load_instance("neo_inst").unwrap();
    cfg.runtime.java_mode = JavaMode::Custom;
    cfg.runtime.java_path = custom_java.display().to_string();
    core.save_instance(&mut cfg).await.unwrap();

    // Start local loopback Maven server serving `.sha256` and `neoforge-21.1.99-installer.jar`.
    let serve_tampered = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let sha_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let tampered_flag = Arc::clone(&serve_tampered);
    let sha_hits_srv = Arc::clone(&sha_hits);
    let good_installer = installer_bytes.clone();
    let good_sha = installer_sha256.clone();
    let rel_jar = "/maven/net/neoforged/neoforge/21.1.99/neoforge-21.1.99-installer.jar";
    let rel_sha = "/maven/net/neoforged/neoforge/21.1.99/neoforge-21.1.99-installer.jar.sha256";
    let app = Router::new()
        .route(rel_sha, {
            let sha = good_sha.clone();
            get(move || {
                let s = sha.clone();
                let hits = Arc::clone(&sha_hits_srv);
                async move {
                    hits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    if tampered_flag.load(std::sync::atomic::Ordering::SeqCst) {
                        "0000000000000000000000000000000000000000000000000000000000000000"
                            .to_owned()
                    } else {
                        s
                    }
                }
            })
        })
        .route(rel_jar, {
            let bytes = good_installer.clone();
            get(move || {
                let b = bytes.clone();
                async move { b }
            })
        });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let loopback_base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    core.mirrors().set_mirror_enabled("mojang", false);
    core.mirrors().register_with_priority(
        Arc::new(BmclapiMirror::new(100, 4).with_base_url(&loopback_base)),
        true,
        Some(100),
    );

    // A) P1-5: Pre-cancelled token propagates ErrorCode::Cancelled cleanly.
    let pre_cancelled = CancellationToken::new();
    pre_cancelled.cancel();
    assert_eq!(
        cli.dispatch(
            request(
                "mc.install_instance",
                json!({ "instance_id": "neo_inst", "download_assets": false })
            ),
            pre_cancelled
        )
        .await
        .unwrap_err()
        .code,
        ErrorCode::Cancelled
    );

    // B) P0-6: Official digest mismatch rejects installer BEFORE reaching processor execution!
    assert_eq!(
        call(
            &cli,
            "mc.install_instance",
            json!({ "instance_id": "neo_inst", "download_assets": false }),
        )
        .await
        .unwrap_err()
        .code,
        ErrorCode::HashMismatch
    );
    assert!(!marker_count_file.exists());

    // Switch mock server to serve matching official SHA-256 digest.
    serve_tampered.store(false, std::sync::atomic::Ordering::SeqCst);

    // C) P0-1: Offline CLI with JavaMode::Custom MUST fail L3 with GuiNotConnected without running custom Java!
    assert_eq!(
        call(
            &cli,
            "mc.install_instance",
            json!({ "instance_id": "neo_inst", "download_assets": false }),
        )
        .await
        .unwrap_err()
        .code,
        ErrorCode::GuiNotConnected
    );
    assert!(!marker_count_file.exists());

    // D) P0-1 TOCTOU guard: Mutating instance config while L3 dialog is open aborts with CloneBaseConflict!
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let blocking_approval = Arc::new(BlockingApproval {
        entered: Arc::clone(&entered),
        release: Arc::clone(&release),
        decision: L3Decision::Approved,
        requests: Mutex::new(Vec::new()),
    });
    let desktop_blocking = CommandDispatcher::new(core.clone(), DispatchChannel::DesktopUi)
        .with_l3_approval_handler(blocking_approval.clone());
    let d_install = desktop_blocking.clone();
    let install_fut = tokio::spawn(async move {
        call(
            &d_install,
            "mc.install_instance",
            json!({ "instance_id": "neo_inst", "download_assets": false }),
        )
        .await
    });
    entered.notified().await;
    {
        let reqs = blocking_approval.requests.lock().unwrap();
        assert_eq!(reqs.len(), 1);
        assert!(reqs[0]
            .target_summary
            .contains(&custom_java.display().to_string()));
        assert!(reqs[0].target_summary.contains("config_sha256="));
    }
    // Mutate instance during L3 window!
    call(
        &desktop_blocking,
        "instance.update",
        json!({ "instance_id": "neo_inst", "name": "ChangedDuringApproval" }),
    )
    .await
    .unwrap();
    release.notify_one();
    assert_eq!(
        install_fut.await.unwrap().unwrap_err().code,
        ErrorCode::CloneBaseConflict
    );
    assert!(
        !marker_count_file.exists(),
        "custom Java must NOT execute when config drifted during L3 window"
    );

    // E) P0-1 Approved with intact fingerprint: executes processor and produces verified output!
    let approval = Arc::new(Approval {
        decision: L3Decision::Approved,
        requests: Mutex::new(Vec::new()),
    });
    let desktop = CommandDispatcher::new(core.clone(), DispatchChannel::DesktopUi)
        .with_l3_approval_handler(approval.clone());
    call(
        &desktop,
        "mc.install_instance",
        json!({ "instance_id": "neo_inst", "download_assets": false }),
    )
    .await
    .unwrap();

    let out_file = pool.library_path(out_rel).unwrap();
    assert_eq!(std::fs::read(&out_file).unwrap(), expected_out_bytes);

    // F) P1-4: Corrupt the non-empty processor output while `.ok` stamp remains on disk ->
    //    `mc.verify_instance` MUST pass `verify_hashes = true`, detect SHA-1 mismatch, re-run processor, and repair!
    let before_verify_hits = sha_hits.load(std::sync::atomic::Ordering::SeqCst);
    std::fs::write(&out_file, b"NON_EMPTY_CORRUPTED_BYTES!!!").unwrap();
    let verify_res = call(
        &desktop,
        "mc.verify_instance",
        json!({ "instance_id": "neo_inst", "download_assets": false }),
    )
    .await
    .unwrap();
    assert_eq!(verify_res["verified_ok"], true);
    assert!(verify_res["repaired_files"].as_u64().unwrap() >= 1);
    assert_eq!(std::fs::read(&out_file).unwrap(), expected_out_bytes);
    assert_eq!(
        sha_hits.load(std::sync::atomic::Ordering::SeqCst) - before_verify_hits,
        1,
        "mc.verify_instance must query official digest exactly once"
    );

    // G) P0-B: Shut down the Maven server completely (`Connection refused` on any network attempt, with `mojang=false`)
    //    to verify 100% offline / BMCLAPI-only launch succeeds via locally-verified SHA-256 sidecar!
    server.abort();
    let _ = server.await;

    // Create an offline account so `mc.launch` can proceed through loader & processor precheck completely offline.
    call(
        &desktop,
        "auth.create_offline",
        json!({ "username": "OfflineTester", "set_as_default": true }),
    )
    .await
    .unwrap();
    let launch_res = call(&desktop, "mc.launch", json!({ "instance_id": "neo_inst" }))
        .await
        .unwrap();
    let run_id = launch_res["run_id"].as_str().unwrap().to_owned();
    let _ = call(&desktop, "mc.stop", json!({ "run_id": run_id })).await;
}
