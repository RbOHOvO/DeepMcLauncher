//! Oversized and malformed subprocess output handling.

use super::*;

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
        program: PathBuf::from("cmd.exe"),
        args: vec![
            "/D".into(),
            "/C".into(),
            "type".into(),
            "oversized_input.txt".into(),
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
                    serde_json::from_value(env.payload.clone()).expect("parse McLogBatch");
                if batch.run_id == handle.run_id {
                    batch_lines.extend(batch.lines);
                }
            } else if env.topic == TOPIC_MC_PROCESS_STATE {
                let st: McProcessStateEvent =
                    serde_json::from_value(env.payload.clone()).expect("parse McProcessStateEvent");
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

#[tokio::test]
async fn shared_multiline_pipe_secret_is_masked_in_log_and_batches() {
    let tmp = tempfile::tempdir().unwrap();
    let bus = EventBus::default();
    let mut rx = bus.subscribe();
    let launcher = ProcessLauncher::new(bus);
    let secret = "confidential-first-half\nconfidential-second-half";
    let redactor = Arc::new(crate::security::Redactor::with_home(""));
    redactor.register("pipe", secret);
    // Place the newline at the end of a 16 KiB pipe read; either half may arrive separately.
    let pad = "x".repeat(16 * 1024 - secret.find('\n').unwrap() - 1);
    std::fs::write(tmp.path().join("input"), format!("{pad}{secret}\npublic\n")).unwrap();
    #[cfg(unix)]
    let (program, args) = ("/bin/cat", vec!["input".into()]);
    #[cfg(windows)]
    let (program, args) = (
        "cmd.exe",
        vec!["/D".into(), "/C".into(), "type input".into()],
    );
    let spec = LaunchCommandSpec {
        program: program.into(),
        args,
        working_dir: tmp.path().to_owned(),
        env: BTreeMap::new(),
    };
    let handle = launcher
        .launch_with_run_id(
            new_run_id(),
            "multiline",
            None,
            &spec,
            vec![],
            GameLogRedactor::Shared(redactor),
            Arc::new(RecordingHook::new()),
            &tokio_util::sync::CancellationToken::new(),
            || {},
        )
        .await
        .unwrap();
    let mut events = String::new();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let event = rx.recv().await.unwrap();
            if event.topic == TOPIC_MC_LOG_BATCH {
                let batch: McLogBatch = serde_json::from_value(event.payload.clone()).unwrap();
                events.push_str(&batch.lines.join("\n"));
            } else if event.topic == TOPIC_MC_PROCESS_STATE {
                let state: McProcessStateEvent =
                    serde_json::from_value(event.payload.clone()).unwrap();
                if state.state == RunState::Exited {
                    break;
                }
            }
        }
    })
    .await
    .unwrap();
    for output in [events, std::fs::read_to_string(handle.log_file).unwrap()] {
        assert!(output.contains("<REDACTED:pipe>"));
        assert!(output.contains("public"));
        for half in secret.lines() {
            assert!(!output.contains(half));
        }
    }
}

#[tokio::test]
async fn complete_lines_with_single_line_dictionary_arrive_before_pipe_closes() {
    use tokio::io::AsyncWriteExt;
    let (mut writer, reader) = tokio::io::duplex(256);
    let dictionary = Arc::new(crate::security::Redactor::with_home(""));
    dictionary.register("token", "a-long-single-line-credential");
    let (tx, mut lines) = tokio::sync::mpsc::channel(1);
    let reader_task = tokio::spawn(super::super::log_redaction::pipe_reader_lossy(
        reader, tx, dictionary,
    ));
    writer.write_all(b"ready\n").await.unwrap();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(2), lines.recv())
            .await
            .unwrap()
            .as_deref(),
        Some("ready")
    );
    drop(writer);
    reader_task.await.unwrap();
}
