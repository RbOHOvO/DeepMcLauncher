//! 副本启动元数据校验及预登记清理回归测试。

use std::{collections::BTreeMap, fs};

use super::*;
use crate::storage::FsPaths;
use crate::types::{GameSpec, InstanceConfig, LoaderKind};

async fn managed_clone() -> (tempfile::TempDir, AppCore, String, PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    let core = AppCore::open(FsPaths::from_roots(temp.path().join("app"), &data)).unwrap();
    core.create_instance(&InstanceConfig::new(
        "source",
        "Source",
        "2025-01-01T00:00:00Z",
        GameSpec {
            mc_version: "1.21.1".into(),
            loader: LoaderKind::Vanilla,
            loader_version: String::new(),
        },
    ))
    .await
    .unwrap();
    let id = core.create_instance_clone("source").await.unwrap().clone_id;
    (temp, core, id, data)
}

#[tokio::test]
async fn corrupt_managed_clone_metadata_blocks_launch() {
    let (_tmp, core, id, data) = managed_clone().await;
    let meta = data.join("clones").join(&id).join("clone_meta.json");
    fs::write(meta, b"{corrupt").unwrap();
    let spec = LaunchCommandSpec {
        program: data.join("must-not-spawn"),
        working_dir: PathBuf::new(),
        args: Vec::new(),
        env: BTreeMap::new(),
    };
    let error = core
        .launch_custom_command_for_instance("source", Some(&id), &spec, Vec::new(), false)
        .await
        .unwrap_err();
    assert_eq!(error.code, crate::ErrorCode::InvalidParams);
    assert!(core
        .db()
        .unwrap()
        .list_active_for_clone(&id)
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn dropped_pending_trial_guard_clears_persisted_registration() {
    let (_tmp, _core, id, data) = managed_clone().await;
    let meta = data.join("clones").join(&id).join("clone_meta.json");
    let read = || serde_json::from_slice::<serde_json::Value>(&fs::read(&meta).unwrap()).unwrap();
    let guard = PendingTrialGuard::register(data, "source", id, "run_cancelled".into()).unwrap();
    assert_eq!(read()["pending_trial_run_id"], "run_cancelled");
    drop(guard);
    assert!(read()["pending_trial_run_id"].is_null());
}

#[tokio::test]
async fn cancelled_launch_cleans_pre_registration_without_spawning() {
    let (_tmp, core, id, data) = managed_clone().await;
    let working_dir = data.join("clones").join(&id);
    let p = core.persistent().unwrap();
    let guard = core
        .instance_locks
        .acquire_for_clone(&id, &p.db)
        .await
        .unwrap();
    let cancel = CancellationToken::new();
    cancel.cancel();
    let spec = LaunchCommandSpec {
        program: working_dir.join("must-not-spawn"),
        working_dir,
        args: Vec::new(),
        env: BTreeMap::new(),
    };
    let error = core
        .spawn_tracked_process_with_run_id(
            p,
            "run_cancelled_test".into(),
            "source",
            Some(&id),
            spec,
            Vec::new(),
            InstanceGuard::local(guard),
            cancel,
            false,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(error.code, crate::ErrorCode::Cancelled);
    assert!(p.db.latest_clone_run_id(&id).unwrap().is_none());
    let metadata: serde_json::Value = serde_json::from_slice(
        &fs::read(data.join("clones").join(&id).join("clone_meta.json")).unwrap(),
    )
    .unwrap();
    assert!(metadata["pending_trial_run_id"].is_null());
    assert!(metadata["launch_fingerprints"].is_null());
}

#[tokio::test]
async fn mismatched_clone_source_is_rejected_before_registration_or_spawn() {
    let (_tmp, core, id, data) = managed_clone().await;
    let meta_path = data.join("clones").join(&id).join("clone_meta.json");
    let mut meta: serde_json::Value =
        serde_json::from_slice(&fs::read(&meta_path).unwrap()).unwrap();
    meta["source_instance_id"] = serde_json::json!("other");
    let tampered = serde_json::to_vec(&meta).unwrap();
    fs::write(&meta_path, &tampered).unwrap();

    let spec = LaunchCommandSpec {
        program: data.join("must-not-spawn"),
        working_dir: PathBuf::new(),
        args: Vec::new(),
        env: BTreeMap::new(),
    };
    let error = core
        .launch_custom_command_for_instance("source", Some(&id), &spec, Vec::new(), false)
        .await
        .unwrap_err();
    assert_eq!(error.code, crate::ErrorCode::SandboxViolation);
    let error =
        clones::record_pending_trial(&data, "source", &id, "trial", BTreeMap::new()).unwrap_err();
    assert_eq!(error.code, crate::ErrorCode::SandboxViolation);
    assert_eq!(fs::read(&meta_path).unwrap(), tampered);
    assert!(core
        .db()
        .unwrap()
        .latest_clone_run_id(&id)
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn busy_or_conflicting_instance_performs_zero_native_writes_before_rejection() {
    use std::io::Write;

    use crate::java::HostPlatform;
    use crate::mc::{SharedPool, VersionJson};
    use crate::types::{JavaMode, LaunchRequest};

    let (_tmp, core, _clone_id, data) = managed_clone().await;
    core.add_offline_account("ZeroWritePlayer", None, true)
        .await
        .unwrap();

    // Configure custom fake executable so Java resolution succeeds without probing system JVMs.
    let fake_java = data.join("fake-java-bin");
    fs::write(&fake_java, b"#!/bin/sh\nexit 0\n").unwrap();
    let mut cfg = core.load_instance("source").unwrap();
    cfg.runtime.java_mode = JavaMode::Custom;
    cfg.runtime.java_path = fake_java.display().to_string();
    core.save_instance(&mut cfg).await.unwrap();

    // Plant a valid native classifier JAR in SharedPool so native extraction WOULD write files if invoked early.
    let pool = SharedPool::from_data_root(&data);
    let host = HostPlatform::current();
    let (os_key, ext) = match host.os {
        crate::java::HostOs::MacOs => ("natives-osx", "dylib"),
        crate::java::HostOs::Windows => ("natives-windows", "dll"),
        crate::java::HostOs::Linux => ("natives-linux", "so"),
    };
    let native_rel = "org/lwjgl/lwjgl-natives-test/1.0.0/lwjgl-natives-test-1.0.0.jar";
    let native_jar = pool.library_path(native_rel).unwrap();
    fs::create_dir_all(native_jar.parent().unwrap()).unwrap();
    {
        let f = fs::File::create(&native_jar).unwrap();
        let mut zip = zip::ZipWriter::new(f);
        zip.start_file(
            format!("libearlywrite.{ext}"),
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
        zip.write_all(b"NATIVE_BINARY_BYTES").unwrap();
        zip.finish().unwrap();
    }

    let version: VersionJson = serde_json::from_value(serde_json::json!({
        "id": "1.21.1",
        "mainClass": "net.minecraft.client.main.Main",
        "libraries": [{
            "name": "org.lwjgl:lwjgl-natives-test:1.0.0",
            "natives": {
                "osx": os_key,
                "windows": os_key,
                "linux": os_key
            },
            "downloads": {
                "classifiers": {
                    os_key: {
                        "path": native_rel,
                        "sha1": "0000000000000000000000000000000000000000",
                        "size": 19,
                        "url": "https://example.invalid/native.jar"
                    }
                }
            }
        }]
    }))
    .unwrap();

    let inst_dir = core.instance_dir("source").unwrap();
    let natives_dir = inst_dir.join(".dmc/natives");
    assert!(!natives_dir.exists());

    // 1. Mark instance busy via unresolved STARTING run in active_runs -> launch must reject BEFORE creating .dmc/natives!
    core.db()
        .unwrap()
        .insert_run_starting("run_busy_guard", "source", None)
        .unwrap();
    let (_, fp) = core.load_instance_with_fingerprint("source").unwrap();
    let req = LaunchRequest {
        instance_id: "source".into(),
        clone_id: None,
        account_id_override: None,
        quick_play_server: None,
        quick_play_singleplayer: None,
        force_multi_launch: false,
    };
    let busy_err = core
        .launch_instance_with_expected_fingerprint(
            &req,
            &version,
            None,
            Some(&fp),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(busy_err.code, crate::ErrorCode::InstanceBusy);
    assert!(
        !natives_dir.exists(),
        "busy instance rejection must perform zero writes to .dmc/natives"
    );

    // 2. Clear active run, plant .dmc/pending_op.json -> even force_multi_launch=true must reject with zero native writes!
    core.db()
        .unwrap()
        .mark_run_exited("run_busy_guard")
        .unwrap();
    let pending_path = inst_dir.join(".dmc/pending_op.json");
    fs::write(&pending_path, br#"{"op_kind":"test"}"#).unwrap();
    let mut multi_req = req.clone();
    multi_req.force_multi_launch = true;
    let pending_err = core
        .launch_instance_with_expected_fingerprint(
            &multi_req,
            &version,
            None,
            Some(&fp),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(pending_err.code, crate::ErrorCode::InstanceBusy);
    assert!(!natives_dir.exists());
    assert!(!inst_dir.join(".dmc/natives-runs").exists());
    fs::remove_file(&pending_path).unwrap();
}
