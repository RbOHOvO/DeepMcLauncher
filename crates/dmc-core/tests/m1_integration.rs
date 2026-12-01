use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::State;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::Response;
use axum::routing::get;
use axum::Router;
use chrono::Utc;
use sha2::{Digest, Sha256};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use dmc_core::auth::{AuthCredentialStore, AuthCredentials};
use dmc_core::mc::LaunchCommandSpec;
use dmc_core::net::downloader::verify::part_path_for;
use dmc_core::net::BmclapiMirror;
use dmc_core::storage::{ConfigStore, FsPaths};
use dmc_core::{
    AccountKind, AccountRecord, AppCapabilitiesEvent, AppCore, AssetKind, DownloadItem, ErrorCode,
    GameSpec, HashSpec, InstanceConfig, LoaderKind, McLogBatch, RedactedSecret, RunState,
    TOPIC_APP_CAPABILITIES, TOPIC_MC_LOG_BATCH,
};

fn test_paths(tmp: &tempfile::TempDir) -> FsPaths {
    FsPaths::from_roots(tmp.path().join("app"), tmp.path().join("data"))
}

fn sample_instance(id: &str, name: &str) -> InstanceConfig {
    InstanceConfig::new(
        id,
        name,
        "2026-11-25T00:00:00Z",
        GameSpec {
            mc_version: "1.21.1".to_string(),
            loader: LoaderKind::Fabric,
            loader_version: "0.16.10".to_string(),
        },
    )
}

#[tokio::test]
async fn e2e_1_launch_lock_write_redaction_stop_and_resume_write() {
    let tmp = tempfile::tempdir().expect("create tempdir");
    let paths = test_paths(&tmp);
    let core = AppCore::open(paths).expect("open AppCore");

    // 1. Register offline account & store sensitive secrets in CredentialVault.
    let offline = core
        .add_offline_account("SteveM1", None, true)
        .await
        .expect("register offline account");
    assert_eq!(offline.kind, AccountKind::Offline);

    let vault_api_key = "sk-live-e2e1-topsecret-998877";
    let vault_custom_secret = "vault_secret_alpha_2026";
    let ephemeral_mc_token = "ephemeral_launch_jwt_777";
    core.vault()
        .expect("vault")
        .set("ai:primary_api_key", RedactedSecret::new(vault_api_key))
        .expect("store api key in vault");
    core.vault()
        .expect("vault")
        .set("custom:token", RedactedSecret::new(vault_custom_secret))
        .expect("store custom secret in vault");

    // 2. Create instance & verify AuthManager resolves default offline account.
    let mut cfg = sample_instance("inst_e2e1", "E2E Launch Pack");
    core.create_instance(&cfg).await.expect("create instance");

    let launch_auth = core
        .prepare_launch_auth("inst_e2e1", None, CancellationToken::new())
        .await
        .expect("prepare offline launch auth");
    assert_eq!(launch_auth.username, "SteveM1");

    // 3. Launch a lightweight blocking child process that prints secrets & multi-'@' proxy URL.
    let mut event_rx = core.events().subscribe();
    let instance_dir = core.instance_dir("inst_e2e1").expect("instance dir");

    #[cfg(unix)]
    let spec = LaunchCommandSpec {
        program: PathBuf::from("/bin/sh"),
        args: vec![
            "-c".to_string(),
            format!(
                "echo 'boot vault={vault_custom_secret} key={vault_api_key}'; \
                 echo 'proxy=http://alice:p@ss@word@proxy.internal:8080/api'; \
                 echo 'auth --accessToken {ephemeral_mc_token}'; \
                 echo 'MARKER_READY_TO_STOP'; \
                 exec sleep 30"
            ),
        ],
        working_dir: instance_dir.clone(),
        env: BTreeMap::new(),
    };
    #[cfg(windows)]
    let spec = LaunchCommandSpec {
        program: PathBuf::from("cmd"),
        args: vec![
            "/C".to_string(),
            format!(
                "echo boot vault={vault_custom_secret} key={vault_api_key} & \
                 echo proxy=http://alice:p@ss@word@proxy.internal:8080/api & \
                 echo auth --accessToken {ephemeral_mc_token} & \
                 echo MARKER_READY_TO_STOP & \
                 ping -n 30 127.0.0.1 >nul"
            ),
        ],
        working_dir: instance_dir.clone(),
        env: BTreeMap::new(),
    };

    let handle = core
        .launch_custom_command_for_instance(
            "inst_e2e1",
            None,
            &spec,
            vec![ephemeral_mc_token.to_string()],
            false,
        )
        .await
        .expect("launch custom command");
    assert!(handle.pid > 0);
    assert!(handle.log_file.starts_with(&instance_dir));

    // Wait for log batch confirming process emitted its lines while still alive.
    let mut saw_ready_marker = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline && !saw_ready_marker {
        if let Ok(Ok(env)) = tokio::time::timeout(Duration::from_millis(200), event_rx.recv()).await
        {
            if env.topic == TOPIC_MC_LOG_BATCH {
                let batch: McLogBatch =
                    serde_json::from_value(env.payload.clone()).expect("parse McLogBatch");
                for line in &batch.lines {
                    assert!(
                        !line.contains(vault_custom_secret),
                        "vault secret leaked to McLogBatch"
                    );
                    assert!(
                        !line.contains(vault_api_key),
                        "vault api key leaked to McLogBatch"
                    );
                    assert!(
                        !line.contains("p@ss@word"),
                        "proxy password leaked to McLogBatch"
                    );
                    assert!(
                        !line.contains(ephemeral_mc_token),
                        "launch token leaked to McLogBatch"
                    );
                    if line.contains("MARKER_READY_TO_STOP") {
                        saw_ready_marker = true;
                    }
                }
            }
        }
    }
    assert!(saw_ready_marker, "expected redacted log batch from process");

    // 4. While process is RUNNING, save_instance MUST be rejected with INSTANCE_BUSY.
    let active_runs = core
        .db()
        .expect("db")
        .list_active_for_instance("inst_e2e1")
        .expect("list active runs");
    assert_eq!(active_runs.len(), 1);
    assert_eq!(active_runs[0].state, RunState::Running);
    assert_eq!(active_runs[0].pid, Some(handle.pid));

    cfg.name = "Updated After Stop".to_string();
    let busy_err = core
        .save_instance(&mut cfg)
        .await
        .expect_err("save_instance must fail while game process is running");
    assert_eq!(busy_err.code, ErrorCode::InstanceBusy);
    assert_eq!(cfg.mutation_rev, 0);
    assert_eq!(
        core.load_instance("inst_e2e1").expect("reload").name,
        "E2E Launch Pack"
    );

    // 5. Stop the process cleanly and verify 100% redacted persisted log file.
    core.stop_run(&handle.run_id)
        .await
        .expect("stop running process");
    assert!(core
        .db()
        .expect("db")
        .list_active_for_instance("inst_e2e1")
        .expect("list active after stop")
        .is_empty());

    let log_text = std::fs::read_to_string(&handle.log_file).expect("read game log file");
    assert!(log_text.contains("MARKER_READY_TO_STOP"));
    assert!(
        !log_text.contains(vault_custom_secret),
        "vault secret leaked into log file"
    );
    assert!(
        !log_text.contains(vault_api_key),
        "api key leaked into log file"
    );
    assert!(
        !log_text.contains("p@ss@word") && !log_text.contains("alice:"),
        "proxy auth leaked into log file"
    );
    assert!(
        !log_text.contains(ephemeral_mc_token),
        "access token leaked into log file"
    );
    assert!(log_text.contains("<REDACTED:secret>"));
    assert!(log_text.contains("http://<REDACTED:proxy_auth>@proxy.internal:8080/api"));
    assert!(log_text.contains("<REDACTED:mc_token>"));

    // 6. After stop, save_instance succeeds and increments mutation_rev.
    core.save_instance(&mut cfg)
        .await
        .expect("save_instance succeeds after process exit");
    assert_eq!(cfg.mutation_rev, 1);
    let reloaded = core.load_instance("inst_e2e1").expect("reload saved");
    assert_eq!(reloaded.name, "Updated After Stop");
    assert_eq!(reloaded.mutation_rev, 1);
}

#[tokio::test]
async fn e2e_2_unresolved_starting_row_blocks_writes_across_restart() {
    let tmp = tempfile::tempdir().expect("create tempdir");
    let paths = test_paths(&tmp);

    {
        let core1 = AppCore::open(paths.clone()).expect("open core1");
        let cfg = sample_instance("inst_e2e2", "Crash Window Pack");
        core1.create_instance(&cfg).await.expect("create instance");

        // Simulate a launcher crash right after writing STARTING and before recording PID.
        core1
            .db()
            .expect("db")
            .insert_run_starting("run_crash_starting_01", "inst_e2e2", None)
            .expect("insert unresolved STARTING row");
    }

    // Reopen AppCore (runs startup AppDb::reconcile_active_runs).
    let core2 = AppCore::open(paths).expect("reopen core2");
    let remaining = core2
        .db()
        .expect("db")
        .list_active_for_instance("inst_e2e2")
        .expect("list active runs");
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].run_id, "run_crash_starting_01");
    assert_eq!(remaining[0].state, RunState::Starting);
    assert_eq!(remaining[0].pid, None);

    // Writes MUST remain blocked until the unresolved STARTING record is resolved.
    let mut cfg = core2.load_instance("inst_e2e2").expect("load instance");
    cfg.name = "Should Not Write".to_string();
    let err = core2
        .save_instance(&mut cfg)
        .await
        .expect_err("unresolved STARTING must block save_instance");
    assert_eq!(err.code, ErrorCode::InstanceBusy);
    assert_eq!(cfg.mutation_rev, 0);

    // Once reconciled/marked exited, writes succeed and advance mutation_rev.
    core2
        .db()
        .expect("db")
        .mark_run_exited("run_crash_starting_01")
        .expect("mark exited");
    core2
        .save_instance(&mut cfg)
        .await
        .expect("save succeeds after STARTING cleared");
    assert_eq!(cfg.mutation_rev, 1);
}

#[tokio::test]
async fn e2e_3_credentials_reopen_auth_manager_and_redactor_linkage() {
    let tmp = tempfile::tempdir().expect("create tempdir");
    let paths = test_paths(&tmp);

    let profile_id = Uuid::new_v4();
    let access_secret = "ms_live_access_secret_2026_e2e3";
    let refresh_secret = "ms_live_refresh_secret_2026_e2e3";

    {
        let core1 = AppCore::open(paths.clone()).expect("open core1");
        let cfg = sample_instance("inst_e2e3", "MSA Pack");
        core1.create_instance(&cfg).await.expect("create instance");

        let account = AccountRecord {
            id: "acc_ms_e2e3".to_string(),
            kind: AccountKind::Microsoft,
            username: "AlexE2E3".to_string(),
            uuid: profile_id.simple().to_string(),
            ms_client_id: None,
            yggdrasil_api_url: None,
            cred_key: Some("cred_ms_e2e3".to_string()),
            skin_url: None,
            updated_at: Utc::now().to_rfc3339(),
        };
        let creds = AuthCredentials::Microsoft {
            profile_id,
            username: "AlexE2E3".to_string(),
            access_token: RedactedSecret::new(access_secret),
            refresh_token: RedactedSecret::new(refresh_secret),
            expires_at: Utc::now().timestamp() + 3600,
        };
        core1
            .save_account_with_credentials(account, &creds, true)
            .await
            .expect("save account and encrypted credentials");
    }

    // Reopen fresh AppCore: CredentialVault::open MUST automatically populate Redactor.
    let core2 = AppCore::open(paths).expect("reopen core2");
    let sample_output =
        format!("reopened trace access={access_secret} refresh={refresh_secret} user=AlexE2E3");
    let redacted = core2.redactor().redact_line(&sample_output);
    assert!(
        !redacted.contains(access_secret),
        "access_token leaked after reopen"
    );
    assert!(
        !redacted.contains(refresh_secret),
        "refresh_token leaked after reopen"
    );
    assert!(redacted.contains("<REDACTED:secret>"));
    assert!(redacted.contains("user=AlexE2E3"));

    // Verify AuthManager loads the decrypted credentials via VaultAuthCredentialStore.
    let stored = core2
        .auth_store()
        .expect("auth store")
        .load("cred_ms_e2e3")
        .await
        .expect("load credentials")
        .expect("credentials exist");
    match stored {
        AuthCredentials::Microsoft {
            profile_id: loaded_id,
            username,
            access_token,
            refresh_token,
            ..
        } => {
            assert_eq!(loaded_id, profile_id);
            assert_eq!(username, "AlexE2E3");
            assert_eq!(access_token.expose_secret(), access_secret);
            assert_eq!(refresh_token.expose_secret(), refresh_secret);
        }
        other => panic!("unexpected credential variant: {other:?}"),
    }

    let tokens = core2
        .prepare_launch_auth("inst_e2e3", None, CancellationToken::new())
        .await
        .expect("prepare Microsoft launch tokens from cached vault");
    assert_eq!(tokens.username, "AlexE2E3");
    assert_eq!(tokens.access_token, access_secret);
    assert_eq!(tokens.user_type, "msa");
    let debug_out = format!("{tokens:?}");
    assert!(!debug_out.contains(access_secret));
    assert!(debug_out.contains("<REDACTED:mc_token>"));
}

#[derive(Clone)]
struct MockMirrorState {
    payload: Arc<Vec<u8>>,
    bmclapi_chunk_sent: Arc<Notify>,
    official_range_seen: Arc<AtomicBool>,
}

async fn bmclapi_stalling_handler(State(state): State<MockMirrorState>) -> Response {
    let first_chunk = state.payload[..8192].to_vec();
    let notify = Arc::clone(&state.bmclapi_chunk_sent);
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<bytes::Bytes, std::io::Error>>(2);

    tokio::spawn(async move {
        let _ = tx.send(Ok(bytes::Bytes::from(first_chunk))).await;
        notify.notify_one();
        // Stall long enough that only immediate cancellation of BMCLAPI completes promptly.
        tokio::time::sleep(Duration::from_secs(30)).await;
    });

    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    });
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_LENGTH, state.payload.len())
        .body(Body::from_stream(stream))
        .expect("build bmclapi response")
}

async fn official_resume_handler(
    State(state): State<MockMirrorState>,
    headers: HeaderMap,
) -> Response {
    let total = state.payload.len();
    if let Some(range_val) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
        if let Some(start_str) = range_val
            .strip_prefix("bytes=")
            .and_then(|rest| rest.strip_suffix('-'))
        {
            if let Ok(start) = start_str.parse::<usize>() {
                if start < total {
                    state.official_range_seen.store(true, Ordering::SeqCst);
                    let slice = state.payload[start..].to_vec();
                    let content_range = format!("bytes {start}-{}/{total}", total - 1);
                    return Response::builder()
                        .status(StatusCode::PARTIAL_CONTENT)
                        .header(header::CONTENT_RANGE, content_range)
                        .header(header::CONTENT_LENGTH, slice.len())
                        .body(Body::from(slice))
                        .expect("build 206 official response");
                }
            }
        }
    }

    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_LENGTH, total)
        .body(Body::from(state.payload.as_ref().clone()))
        .expect("build 200 official response")
}

#[tokio::test]
async fn e2e_4_hot_disable_bmclapi_updates_config_broadcasts_capabilities_and_resumes_on_official()
{
    let tmp = tempfile::tempdir().expect("create tempdir");
    let paths = test_paths(&tmp);
    let core = AppCore::open(paths.clone()).expect("open AppCore");

    let payload: Vec<u8> = (0..(64 * 1024)).map(|i| ((i * 31) % 251) as u8).collect();
    let expected_sha256 = hex::encode(Sha256::digest(&payload));

    let state = MockMirrorState {
        payload: Arc::new(payload.clone()),
        bmclapi_chunk_sent: Arc::new(Notify::new()),
        official_range_seen: Arc::new(AtomicBool::new(false)),
    };

    let router = Router::new()
        .route("/bmclapi/objects/test.bin", get(bmclapi_stalling_handler))
        .route("/official/objects/test.bin", get(official_resume_handler))
        .with_state(state.clone());

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind local mock server");
    let addr = listener.local_addr().expect("mock addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    let official_base = format!("http://{addr}/official");
    let bmclapi_base = format!("http://{addr}/bmclapi");

    // Override BMCLAPI mirror endpoint to target our local mock server.
    core.mirrors().register_with_priority(
        Arc::new(
            BmclapiMirror::new(100, 4)
                .with_base_url(&bmclapi_base)
                .with_custom_rewrite(&official_base, &bmclapi_base),
        ),
        true,
        Some(100),
    );
    assert!(core.mirrors().is_mirror_enabled("bmclapi"));
    assert!(core.mirrors().is_mirror_enabled("mojang"));

    let mut event_rx = core.events().subscribe();
    let dest = core
        .paths()
        .expect("paths")
        .data_root
        .join("cache/downloads/e2e4_test.bin");

    let item = DownloadItem {
        url: format!("{official_base}/objects/test.bin"),
        asset_kind: AssetKind::Library,
        dest_path: dest.clone(),
        hash: Some(HashSpec::Sha256(expected_sha256)),
        expected_size: Some(payload.len() as u64),
        allow_mirrors: true,
    };

    let downloader = core.downloader().clone();
    let dl_task = tokio::spawn(async move {
        downloader
            .download_one("e2e4_hot_switch", item, CancellationToken::new())
            .await
    });

    // Wait until BMCLAPI has streamed the initial 8 KiB chunk and it is flushed to .part.
    tokio::time::timeout(Duration::from_secs(5), state.bmclapi_chunk_sent.notified())
        .await
        .expect("bmclapi handler should start streaming");
    let checkpoint = part_path_for(&dest);
    let stage = checkpoint.parent().unwrap();
    let part_deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < part_deadline {
        if std::fs::read_dir(stage)
            .into_iter()
            .flatten()
            .flatten()
            .any(|entry| {
                let file_name = entry.file_name();
                let name = file_name.to_string_lossy();
                name.ends_with(".part") && entry.metadata().is_ok_and(|meta| meta.len() >= 8192)
            })
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    // Hot-disable BMCLAPI through AppCore while the stream is stalled mid-file!
    core.set_mirror_enabled("bmclapi", false)
        .await
        .expect("hot-disable bmclapi");

    // 1. Verify config.toml persisted bmclapi.enabled = false.
    assert!(!core.config_snapshot().await.mirrors.bmclapi.enabled);
    let persisted = ConfigStore::new(&paths.app_dir)
        .load()
        .expect("load persisted config.toml");
    assert!(!persisted.mirrors.bmclapi.enabled);
    assert!(persisted.mirrors.mojang.enabled);

    // 2. Verify TOPIC_APP_CAPABILITIES event reflects bmclapi_mirror = false.
    let mut saw_caps_false = false;
    let caps_deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < caps_deadline && !saw_caps_false {
        if let Ok(Ok(env)) = tokio::time::timeout(Duration::from_millis(200), event_rx.recv()).await
        {
            if env.topic == TOPIC_APP_CAPABILITIES {
                let caps: AppCapabilitiesEvent = serde_json::from_value(env.payload.clone())
                    .expect("parse AppCapabilitiesEvent");
                if caps.features.get("bmclapi_mirror") == Some(&false) {
                    saw_caps_false = true;
                }
            }
        }
    }
    assert!(
        saw_caps_false,
        "expected TOPIC_APP_CAPABILITIES event with bmclapi_mirror = false"
    );

    // 3. Verify the in-flight download seamlessly failed over and resumed via HTTP 206 on official.
    let report = tokio::time::timeout(Duration::from_secs(5), dl_task)
        .await
        .expect("download must not wait for stalled bmclapi")
        .expect("join download task")
        .expect("download should complete via official fallback");

    assert_eq!(report.completed_files, 1);
    assert!(
        report.fallback_to_official_count >= 1,
        "expected fallback to official mirror"
    );
    assert!(
        state.official_range_seen.load(Ordering::SeqCst),
        "expected official mirror to receive HTTP Range resume from .part"
    );
    assert_eq!(std::fs::read(&dest).expect("read downloaded file"), payload);
    assert!(
        std::fs::read_dir(stage).unwrap().all(|entry| !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .ends_with(".part")),
        "staging and checkpoint files should be finalized"
    );
}

#[tokio::test]
async fn e2e_5_app_lock_pending_op_clone_and_working_dir_guards() {
    let tmp = tempfile::tempdir().expect("create tempdir");
    let paths = test_paths(&tmp);

    let core = AppCore::open(paths.clone()).expect("open primary AppCore");

    // 1. A4: Opening a second persistent AppCore on the same AppDir while `core` is alive MUST fail with InstanceBusy.
    let second_err = match AppCore::open(paths.clone()) {
        Ok(_) => panic!("second concurrent AppCore::open must be blocked by AppLock"),
        Err(err) => err,
    };
    assert_eq!(second_err.code, ErrorCode::InstanceBusy);

    let cfg = sample_instance("inst_e2e5", "Guard Pack");
    core.create_instance(&cfg).await.expect("create inst_e2e5");

    // 2. A1: Traversal instance_id / clone_id and untrusted working_dir MUST be blocked.
    assert_eq!(
        core.instance_dir("../escape")
            .expect_err("traversal instance_id must fail")
            .code,
        ErrorCode::InvalidParams
    );

    let untrusted_spec = LaunchCommandSpec {
        program: PathBuf::from("/bin/echo"),
        args: vec!["hello".to_string()],
        working_dir: tmp.path().to_path_buf(),
        env: BTreeMap::new(),
    };
    let wd_err = core
        .launch_custom_command_for_instance("inst_e2e5", None, &untrusted_spec, vec![], false)
        .await
        .expect_err("arbitrary working_dir must be rejected");
    assert_eq!(wd_err.code, ErrorCode::SandboxViolation);

    let empty_wd_spec = LaunchCommandSpec {
        program: PathBuf::from("/bin/echo"),
        args: vec!["hello".to_string()],
        working_dir: PathBuf::new(),
        env: BTreeMap::new(),
    };
    let bad_clone_err = core
        .launch_custom_command_for_instance(
            "inst_e2e5",
            Some("../escape"),
            &empty_wd_spec,
            vec![],
            false,
        )
        .await
        .expect_err("traversal clone_id must fail");
    assert_eq!(bad_clone_err.code, ErrorCode::InvalidParams);

    let invalid_clone_fmt_err = core
        .launch_custom_command_for_instance(
            "inst_e2e5",
            Some("clone_nonexistent"),
            &empty_wd_spec,
            vec![],
            false,
        )
        .await
        .expect_err("unmanaged clone_id format must fail");
    assert_eq!(invalid_clone_fmt_err.code, ErrorCode::SandboxViolation);

    let missing_clone_err = core
        .launch_custom_command_for_instance(
            "inst_e2e5",
            Some("clone_01ARZ3NDEKTSV4RRFFQ69G5FAV"),
            &empty_wd_spec,
            vec![],
            false,
        )
        .await
        .expect_err("nonexistent clone_id must fail");
    assert_eq!(missing_clone_err.code, ErrorCode::NotFound);

    // 3. A2: Residual `.dmc/pending_op.json` MUST block launching (even with force_multi_launch = true).
    let inst_dir = core.instance_dir("inst_e2e5").expect("inst dir");
    let pending_path = inst_dir.join(".dmc/pending_op.json");
    std::fs::write(&pending_path, br#"{"op_kind":"test"}"#).expect("write residual pending_op");

    let pending_err = core
        .launch_custom_command_for_instance("inst_e2e5", None, &empty_wd_spec, vec![], true)
        .await
        .expect_err("residual pending_op.json must block launch");
    assert_eq!(pending_err.code, ErrorCode::InstanceBusy);
    assert!(core
        .db()
        .expect("db")
        .list_active_for_instance("inst_e2e5")
        .expect("list active")
        .is_empty());

    std::fs::remove_file(&pending_path).expect("remove residual pending_op");

    // 4. A15/A16/A18: Config validation rejects plaintext proxy userinfo & invalid concurrency; cred_key trims cleanly.
    let mut bad_cfg = core.config_snapshot().await;
    bad_cfg.network.proxy_host = Some("alice:secret@proxy.example.com".to_string());
    assert_eq!(
        core.save_config(bad_cfg)
            .await
            .expect_err("plaintext proxy userinfo must be rejected")
            .code,
        ErrorCode::InvalidParams
    );

    let mut bad_conc = core.config_snapshot().await;
    bad_conc.network.max_concurrency = 0;
    assert_eq!(
        core.save_config(bad_conc)
            .await
            .expect_err("zero max_concurrency must be rejected")
            .code,
        ErrorCode::InvalidParams
    );

    let pid_uuid = Uuid::new_v4();
    let padded_acc = AccountRecord {
        id: "acc_padded".to_string(),
        kind: AccountKind::Microsoft,
        username: "TrimmedUser".to_string(),
        uuid: pid_uuid.simple().to_string(),
        ms_client_id: None,
        yggdrasil_api_url: None,
        cred_key: Some("  cred_padded_key  ".to_string()),
        skin_url: None,
        updated_at: Utc::now().to_rfc3339(),
    };
    let creds = AuthCredentials::Microsoft {
        profile_id: pid_uuid,
        username: "TrimmedUser".to_string(),
        access_token: RedactedSecret::new("tok_trimmed_access_99"),
        refresh_token: RedactedSecret::new("tok_trimmed_refresh_99"),
        expires_at: Utc::now().timestamp() + 3600,
    };
    core.save_account_with_credentials(padded_acc, &creds, true)
        .await
        .expect("save padded cred_key account");
    let saved_acc = core
        .config_snapshot()
        .await
        .accounts
        .into_iter()
        .find(|a| a.id == "acc_padded")
        .expect("account persisted");
    assert_eq!(saved_acc.cred_key.as_deref(), Some("cred_padded_key"));

    let prepared = core
        .prepare_launch_auth("inst_e2e5", Some("acc_padded"), CancellationToken::new())
        .await
        .expect("prepare auth with normalized cred_key");
    assert_eq!(prepared.access_token, "tok_trimmed_access_99");

    // Dropping `core` releases `AppLock` so reopening immediately succeeds.
    drop(core);
    let reopened = AppCore::open(paths).expect("reopen after dropping AppCore");
    assert_eq!(reopened.list_instances().expect("list").len(), 1);
}

#[tokio::test]
async fn e2e_6_hot_reload_network_config_zero_split_brain_and_clone_lock_isolation() {
    use dmc_core::ProxyKind;
    use std::sync::atomic::AtomicUsize;

    let tmp = tempfile::tempdir().expect("create tempdir");
    let paths = test_paths(&tmp);
    let core = AppCore::open(paths.clone()).expect("open AppCore");

    // ── Part A: Runtime proxy/concurrency/UA hot-reload + pre-persist failure atomicity (Fix #3) ──
    let proxy_hits = Arc::new(AtomicUsize::new(0));
    let proxy_hits_srv = Arc::clone(&proxy_hits);
    let seen_ua = Arc::new(std::sync::Mutex::new(String::new()));
    let seen_ua_srv = Arc::clone(&seen_ua);

    let proxy_payload = b"hot-swapped-proxy-response-v2".to_vec();
    let proxy_payload_sha256 = hex::encode(Sha256::digest(&proxy_payload));
    let proxy_payload_srv = proxy_payload.clone();

    let proxy_app = Router::new().fallback(move |headers: HeaderMap| {
        let hits = Arc::clone(&proxy_hits_srv);
        let ua_slot = Arc::clone(&seen_ua_srv);
        let body = proxy_payload_srv.clone();
        async move {
            hits.fetch_add(1, Ordering::SeqCst);
            if let Some(ua) = headers
                .get(header::USER_AGENT)
                .and_then(|v| v.to_str().ok())
            {
                *ua_slot.lock().unwrap() = ua.to_string();
            }
            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_LENGTH, body.len())
                .body(Body::from(body))
                .unwrap()
        }
    });
    let proxy_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock HTTP proxy");
    let proxy_addr = proxy_listener.local_addr().unwrap();
    let proxy_srv = tokio::spawn(async move {
        let _ = axum::serve(proxy_listener, proxy_app).await;
    });

    assert_eq!(core.downloader().max_concurrency(), 16);

    let mut hot_cfg = core.config_snapshot().await;
    hot_cfg.network.max_concurrency = 3;
    hot_cfg.network.user_agent = "HotSwapBench/2.0".to_string();
    hot_cfg.network.proxy_kind = ProxyKind::Http;
    hot_cfg.network.proxy_host = Some("127.0.0.1".to_string());
    hot_cfg.network.proxy_port = Some(proxy_addr.port());
    core.save_config(hot_cfg)
        .await
        .expect("hot-reload network config");

    assert_eq!(core.downloader().max_concurrency(), 3);
    assert!(core.net_client().user_agent().contains("HotSwapBench/2.0"));

    // Verify `NetClient::get_bytes` AND `MultiSourceDownloader::download_one` immediately route via
    // the hot-swapped HTTP proxy (`.invalid` host would fail without the proxy!).
    let cancel = CancellationToken::new();
    let got_bytes = core
        .net_client()
        .get_bytes("http://routed-through-proxy.invalid/meta.bin", &cancel)
        .await
        .expect("NetClient must route via hot-swapped HTTP proxy");
    assert_eq!(&got_bytes[..], &proxy_payload[..]);
    assert!(seen_ua.lock().unwrap().contains("HotSwapBench/2.0"));

    let dl_dest = paths.data_root.join("cache/downloads/e2e6_proxied.bin");
    core.downloader()
        .download_one(
            "e2e6_proxied",
            DownloadItem {
                url: "http://routed-through-proxy.invalid/file.bin".to_string(),
                asset_kind: AssetKind::Mod,
                dest_path: dl_dest.clone(),
                hash: Some(HashSpec::Sha256(proxy_payload_sha256)),
                expected_size: Some(proxy_payload.len() as u64),
                allow_mirrors: false,
            },
            cancel,
        )
        .await
        .expect("MultiSourceDownloader must use hot-swapped HTTP proxy");
    assert_eq!(std::fs::read(&dl_dest).unwrap(), proxy_payload);
    assert!(proxy_hits.load(Ordering::SeqCst) >= 2);

    // Pre-persist validation failure MUST leave both `config.toml` on disk and live memory untouched.
    let mut broken_cfg = core.config_snapshot().await;
    broken_cfg.network.max_concurrency = 7;
    broken_cfg.network.proxy_kind = ProxyKind::Http;
    broken_cfg.network.proxy_host = None;
    assert!(core.save_config(broken_cfg).await.is_err());
    assert_eq!(core.downloader().max_concurrency(), 3);
    let disk_cfg = ConfigStore::new(&paths.app_dir)
        .load()
        .expect("load disk config");
    assert_eq!(disk_cfg.network.max_concurrency, 3);

    // ── Part B: `acquire_for_clone` E2E isolation vs formal instance & delete guard (Fix #5b/#6) ──
    let mut host_cfg = sample_instance("inst_e2e6", "Clone Host Pack");
    core.create_instance(&host_cfg)
        .await
        .expect("create inst_e2e6");

    let clone_a_meta = core
        .create_instance_clone("inst_e2e6")
        .await
        .expect("create clone A");
    let clone_b_meta = core
        .create_instance_clone("inst_e2e6")
        .await
        .expect("create clone B");
    let clone_a_id = clone_a_meta.clone_id;
    let clone_b_id = clone_b_meta.clone_id;

    #[cfg(unix)]
    let sleep_spec = LaunchCommandSpec {
        program: PathBuf::from("/bin/sleep"),
        args: vec!["20".to_string()],
        working_dir: PathBuf::new(),
        env: BTreeMap::new(),
    };
    #[cfg(windows)]
    let sleep_spec = LaunchCommandSpec {
        program: PathBuf::from("ping"),
        args: vec!["-n".to_string(), "20".to_string(), "127.0.0.1".to_string()],
        working_dir: PathBuf::new(),
        env: BTreeMap::new(),
    };

    let clone_a = core
        .launch_custom_command_for_instance(
            "inst_e2e6",
            Some(&clone_a_id),
            &sleep_spec,
            vec![],
            false,
        )
        .await
        .expect("launch clone A");

    // 1. Launching the SAME `clone_id` again must be rejected with `InstanceBusy`.
    let dup_clone_err = core
        .launch_custom_command_for_instance(
            "inst_e2e6",
            Some(&clone_a_id),
            &sleep_spec,
            vec![],
            false,
        )
        .await
        .expect_err("duplicate launch on same clone_id must fail");
    assert_eq!(dup_clone_err.code, ErrorCode::InstanceBusy);

    // 2. Launching a DIFFERENT `clone_id` AND mutating the formal instance MUST succeed!
    let clone_b = core
        .launch_custom_command_for_instance(
            "inst_e2e6",
            Some(&clone_b_id),
            &sleep_spec,
            vec![],
            false,
        )
        .await
        .expect("launch independent clone B concurrently");

    host_cfg.name = "Mutated While Clones Running".to_string();
    core.save_instance(&mut host_cfg)
        .await
        .expect("running clones must NOT block formal instance save_instance");
    assert_eq!(host_cfg.mutation_rev, 1);

    // 3. Deleting the parent formal instance while clones are running MUST fail with `InstanceBusy`.
    let del_busy = core
        .delete_instance_after_approval("inst_e2e6")
        .await
        .expect_err("deleting parent instance with active clones must fail");
    assert_eq!(del_busy.code, ErrorCode::InstanceBusy);

    // 4. Stop both clones cleanly, then parent deletion succeeds.
    core.stop_run(&clone_a.run_id).await.expect("stop clone A");
    core.stop_run(&clone_b.run_id).await.expect("stop clone B");
    core.delete_instance_after_approval("inst_e2e6")
        .await
        .expect("delete parent instance after clones exit");

    proxy_srv.abort();
}
