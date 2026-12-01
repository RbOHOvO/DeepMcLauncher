//! Follow a tracked game's Unicode evidence through logs, artifacts, sessions, HTTP and crash ZIP.

use std::{collections::BTreeSet, fs, path::Path, time::Duration};

use dmc_core::{
    events::{TOPIC_MC_LOG_BATCH, TOPIC_MC_PROCESS_STATE},
    mc::{modpack::extract_modpack_overrides, LaunchCommandSpec},
};
use serde_json::{json, Value};

use crate::{
    fixture::{Harness, API_KEY, INSTANCE},
    sse::{done, Server},
};

const TOKEN: &str = "sk-test-fixture-bearer-2026";
const PASSWORD: &str = "p@ss-test-fixture";
const FILE_SECRET: &str = "fixture-private-report-name";
const QUERY: &str = "fixture-needle-beyond-preview";
const SID: &str = "evidence-owner";
const CHILD: &str = "DMC_E2E_ARTIFACT_CHILD";

#[test]
fn emit_fixture_evidence() {
    if std::env::var_os(CHILD).is_none() {
        return;
    }
    let raw = fs::read_to_string("config/game-evidence.txt").unwrap();
    // Produce run-owned files in the actual child so timestamps and native PID
    // belong to this run even when exporting several turns later.
    fs::create_dir_all("logs").unwrap();
    fs::create_dir_all("crash-reports").unwrap();
    fs::write("logs/latest.log", &raw).unwrap();
    fs::write(format!("crash-reports/crash-{FILE_SECRET}.txt"), &raw).unwrap();
    fs::write(format!("hs_err_pid{}.log", std::process::id()), &raw).unwrap();
    println!("\n{raw}");
}

struct Secrets {
    home: String,
    test_home: String,
}

impl Secrets {
    fn new(h: &Harness) -> Self {
        let home = std::env::var(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).unwrap();
        let temp_home = h.core.paths().unwrap().app_dir.join("fixture-home");
        fs::create_dir(&temp_home).unwrap();
        let test_home = temp_home.to_str().unwrap().replace('\\', "/");
        // Exercise the native host-home matcher and a synthetic private path without
        // changing HOME/USERPROFILE for other concurrently executing tests.
        h.core.redactor().register("fixture_home", &test_home);
        h.core.redactor().register("private_filename", FILE_SECRET);
        Self { home, test_home }
    }

    fn input(&self) -> String {
        format!(
            "Bearer {TOKEN} http://user:{PASSWORD}@proxy.fixture:8080 {}/world {}/fixture.txt",
            self.home, self.test_home
        )
    }

    fn check_absent(&self, data: &[u8]) {
        for secret in [
            TOKEN,
            PASSWORD,
            FILE_SECRET,
            API_KEY,
            &self.home,
            &self.test_home,
        ] {
            let escaped = serde_json::to_string(secret).unwrap();
            for spelling in [secret, escaped.trim_matches('"')] {
                assert!(
                    !data
                        .windows(spelling.len())
                        .any(|w| w == spelling.as_bytes()),
                    "unredacted fixture data"
                );
            }
        }
    }

    fn check_markers(&self, data: &str) {
        self.check_absent(data.as_bytes());
        for expected in [
            "<REDACTED:proxy_auth>",
            "<REDACTED:token>",
            "<USER_HOME>",
            "<REDACTED:fixture_home>",
        ] {
            assert!(data.contains(expected), "missing marker {expected}");
        }
    }
}

async fn game(h: &Harness, secrets: &Secrets) -> (String, u32) {
    let mut raw = String::new();
    for i in 0..128 {
        let hit = if i >= 125 { QUERY } else { "ordinary" };
        raw.push_str(&format!(
            "[main/INFO] row-{i} {} {hit} {}\n",
            secrets.input(),
            "诊断证据".repeat(65)
        ));
    }
    assert!(raw.len() > 65536);
    fs::create_dir_all(h.root.join("config")).unwrap();
    fs::write(h.root.join("config/game-evidence.txt"), raw).unwrap();
    let mut rx = h.core.events().subscribe();
    let handle = h
        .core
        .launch_custom_command_for_instance(
            INSTANCE,
            None,
            &LaunchCommandSpec {
                program: std::env::current_exe().unwrap(),
                args: ["--exact", "artifacts::emit_fixture_evidence", "--nocapture"]
                    .map(String::from)
                    .into(),
                env: [(CHILD.to_owned(), "1".to_owned())].into(),
                working_dir: Default::default(),
            },
            vec![],
            false,
        )
        .await
        .unwrap();
    let batches = tokio::time::timeout(Duration::from_secs(30), async {
        let mut logs = String::new();
        loop {
            let event = rx.recv().await.unwrap();
            if event.payload["run_id"] != handle.run_id {
                continue;
            }
            if event.topic == TOPIC_MC_LOG_BATCH {
                logs.push_str(&event.payload.to_string());
            }
            if event.topic == TOPIC_MC_PROCESS_STATE
                && event.payload["state"]
                    .as_str()
                    .is_some_and(|s| s.eq_ignore_ascii_case("exited"))
            {
                break logs;
            }
        }
    })
    .await
    .expect("tracked game did not exit");
    secrets.check_markers(&batches);
    let log = fs::read_to_string(&handle.log_file).unwrap();
    secrets.check_markers(&log);
    assert!(log.len() > 65536 && log.contains(QUERY));
    (handle.run_id, handle.pid)
}

fn inspect_files(root: &Path, dir: &Path, secrets: &Secrets, files: &mut BTreeSet<String>) {
    for entry in fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        let name = path
            .strip_prefix(root)
            .unwrap()
            .to_str()
            .unwrap()
            .replace('\\', "/");
        secrets.check_absent(name.as_bytes());
        if entry.file_type().unwrap().is_dir() {
            inspect_files(root, &path, secrets, files);
        } else {
            let text = fs::read_to_string(path).unwrap();
            secrets.check_absent(text.as_bytes());
            if name.starts_with("crash_and_logs/") {
                secrets.check_markers(&text);
                assert!(text.contains(QUERY));
            }
            assert!(files.insert(name));
        }
    }
}

#[tokio::test]
async fn tracked_evidence_is_private_across_all_five_exits() {
    let h = Harness::new().await;
    let server = Server::start().await;
    h.connect(&server).await;
    let secrets = Secrets::new(&h);
    let (run, pid) = game(&h, &secrets).await;
    // Supply the raw evidence directly too. A broken downstream redactor should be
    // observable even if the tracked game's logger has already scrubbed its output.
    server.push(done("Received evidence."));
    h.send(SID, &secrets.input(), "default", None).await;
    let user_request = server.last();
    let user_message = user_request["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| {
            m["role"] == "user" && m["content"].as_str().is_some_and(|s| s.contains("Bearer"))
        })
        .expect("missing user-supplied evidence");
    secrets.check_markers(user_message["content"].as_str().unwrap());
    let direct = h
        .tool(
            &server,
            SID,
            "raw_evidence",
            "workspace.read",
            json!({
                "instance_id":INSTANCE,"rel_path":"config/game-evidence.txt","limit_lines":200
            }),
        )
        .await;
    secrets.check_markers(&direct.to_string());
    let artifact_dir = h
        .core
        .paths()
        .unwrap()
        .data_root
        .join("cache/artifacts")
        .join(SID);
    let direct_id = direct["artifact_id"].as_str().unwrap();
    secrets
        .check_markers(&fs::read_to_string(artifact_dir.join(format!("{direct_id}.txt"))).unwrap());
    let output = h
        .tool(
            &server,
            SID,
            "log",
            "log.read",
            json!({"run_id":run,"tail_lines":400}),
        )
        .await;
    secrets.check_absent(output.to_string().as_bytes());
    let id = output["artifact_id"].as_str().unwrap();
    assert!(!output.to_string().contains(QUERY));
    let artifact = fs::read_to_string(artifact_dir.join(format!("{id}.txt"))).unwrap();
    secrets.check_markers(&artifact);
    assert!(artifact.len() > 65536 && artifact.contains(QUERY));
    let args =
        |offset| json!({"artifact_id":id,"query":QUERY,"offset_line":offset,"limit_lines":1});
    for (n, call) in ["page0", "page1", "page2"].into_iter().enumerate() {
        let page = h.tool(&server, SID, call, "artifact.read", args(n)).await;
        assert_eq!(page["total_lines"], 3);
        assert_eq!(page["offset_line"], n);
        assert_eq!(page["lines"].as_array().unwrap().len(), 1);
        let line = page["lines"][0].as_str().unwrap();
        assert!(line.contains(&format!("row-{}", 125 + n)) && line.contains(QUERY));
        secrets.check_markers(line);
        assert_eq!(page["next_offset_line"], json!((n < 2).then_some(n + 1)));
    }
    let denied = h
        .tool(
            &server,
            "evidence-stranger",
            "foreign",
            "artifact.read",
            args(0),
        )
        .await;
    assert_eq!(denied["error"]["code"], "SANDBOX_VIOLATION");
    assert!(!denied.to_string().contains("row-125"));

    let diary = h.root.join(".dmc/sessions").join(format!("{SID}.jsonl"));
    let journal = fs::read_to_string(diary).unwrap();
    secrets.check_markers(&journal);
    assert!(journal.contains(QUERY));
    let requests = server.raw();
    let mut saw_evidence = false;
    for raw in requests {
        secrets.check_absent(&raw);
        let body: Value = serde_json::from_slice(&raw).unwrap();
        for m in body["messages"].as_array().unwrap() {
            if m["role"] == "tool" && m["content"].as_str().is_some_and(|s| s.contains("row-125")) {
                secrets.check_markers(m["content"].as_str().unwrap());
                saw_evidence = true;
            }
        }
    }
    assert!(saw_evidence);

    verify_zip(&h, &secrets, run, pid).await;
}

#[tokio::test]
async fn tracked_game_and_zip_scrub_untrusted_files_offline() {
    let h = Harness::new().await;
    let secrets = Secrets::new(&h);
    let (run, pid) = game(&h, &secrets).await;
    verify_zip(&h, &secrets, run, pid).await;
}

async fn verify_zip(h: &Harness, secrets: &Secrets, run: String, pid: u32) {
    let paths = h.core.paths().unwrap();
    let zip = paths.app_dir.join("evidence.zip");
    let exported = h
        .core
        .export_instance_crash_bundle(INSTANCE, Some(run), Some(0), &zip)
        .await
        .unwrap();
    secrets.check_absent(&fs::read(&zip).unwrap()); // includes raw directory member names
    let decoded = paths.app_dir.join("decoded");
    fs::create_dir(&decoded).unwrap();
    let count = extract_modpack_overrides(&zip, &[String::new()], &decoded).unwrap();
    assert_eq!(count, exported.file_count);
    let mut files = BTreeSet::new();
    inspect_files(&decoded, &decoded, secrets, &mut files);
    assert_eq!(files.len(), 7);
    for name in [
        "summary.txt",
        "mods_list.txt",
        "instance_safe.toml",
        "crash_and_logs/game_log.txt",
        "crash_and_logs/logs/latest.log",
        &format!("crash_and_logs/hs_err_pid{pid}.log"),
    ] {
        assert!(files.contains(name), "missing {name}");
    }
    assert!(files
        .iter()
        .any(|p| p.starts_with("crash_and_logs/redacted/source-")));
}
