//! 使用临时双根目录验证二进制的离线命令、退出码与持久化。

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};

use dmc_core::storage::{generate_api_token, write_api_endpoint, ApiEndpointInfo};
use serde_json::{json, Value};
use tempfile::TempDir;

struct Cli {
    _tmp: TempDir,
    app: PathBuf,
    data: PathBuf,
}

impl Cli {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        Self {
            app: tmp.path().join("app"),
            data: tmp.path().join("data"),
            _tmp: tmp,
        }
    }

    fn output(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_dmc"))
            .arg("--app-dir")
            .arg(&self.app)
            .arg("--data-root")
            .arg(&self.data)
            .args(args)
            .output()
            .unwrap()
    }

    fn run(&self, args: &[&str], exit: i32) -> Value {
        check_output(self.output(args), exit)
    }

    fn create(&self) {
        let response = self.run(
            &[
                "instance",
                "create",
                "--id",
                "sample",
                "--name",
                "测试实例",
                "--mc-version",
                "1.21.1",
                "--loader",
                "quilt",
                "--loader-version",
                "0.27.0",
            ],
            0,
        );
        assert_eq!(response["result"]["game"]["loader"], "quilt");
    }

    fn core_call(&self, command: &str, params: Value, exit: i32) -> Value {
        self.run(&["call", command, "--json", &params.to_string()], exit)
    }
}

fn check_output(output: Output, exit: i32) -> Value {
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(
        output.status.code(),
        Some(exit),
        "{stdout} {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(stdout.lines().count(), 1, "{stdout:?}");
    assert!(stdout.ends_with('\n'));
    let parsed: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(parsed["ok"], exit == 0, "{parsed}");
    parsed
}

#[test]
fn status_resolves_roots_and_stale_server_falls_back() {
    let cli = Cli::new();
    write_api_endpoint(
        &cli.app,
        &ApiEndpointInfo {
            port: 1,
            token: generate_api_token(),
            pid: std::process::id(),
            version: "stale".into(),
        },
    )
    .unwrap();
    let status = cli.run(&["status"], 0);
    assert_eq!(status["result"]["mode"], "offline");
    assert_eq!(status["result"]["version"], env!("CARGO_PKG_VERSION"));
    assert!(status["result"]["capabilities"]["features"].is_object());
    assert!(cli.app.join("run/app.lock").exists());
    assert!(cli.data.join("instances").is_dir());

    let output = Command::new(env!("CARGO_BIN_EXE_dmc"))
        .env("DMC_APP_DIR", &cli.app)
        .env("DMC_DATA_ROOT", &cli.data)
        .arg("status")
        .output()
        .unwrap();
    assert_eq!(check_output(output, 0)["result"]["mode"], "offline");
}

#[test]
fn schema_is_deterministic_and_argument_errors_are_json() {
    let cli = Cli::new();
    let a = cli.output(&["schema"]);
    let b = cli.output(&["schema"]);
    assert_eq!(a.stdout, b.stdout);
    let all = check_output(a, 0);
    let filtered = cli.run(&["schema", "--command", "jar.inspect"], 0);
    assert_eq!(
        filtered["result"]["jar.inspect"],
        all["result"]["jar.inspect"]
    );
    assert_eq!(filtered["result"].as_object().unwrap().len(), 1);
    assert_eq!(
        cli.run(&["schema", "--command", "bad.id"], 1)["error"]["code"],
        "NOT_FOUND"
    );
    for args in [
        &["call", "config.get", "--json", "{"][..],
        &["call", "config.get", "--json", "42"],
        &["call"],
        &["bad-subcommand"],
    ] {
        assert_eq!(cli.run(args, 2)["error"]["code"], "INVALID_PARAMS");
    }
    let help = cli.output(&["--help"]);
    assert!(help.status.success());
    assert!(help.stdout.is_empty());
    assert!(!help.stderr.is_empty());
    assert!(!cli.app.exists());
}

#[test]
fn instances_inspection_snapshots_and_local_dictionary_use_persistent_core() {
    let cli = Cli::new();
    cli.create();
    let listed = cli.run(&["instance", "list"], 0);
    assert_eq!(listed["result"][0]["name"], "测试实例");
    assert!(cli.run(&["inspect", "sample"], 0)["result"].is_object());
    assert_eq!(
        cli.run(&["launch", "missing-instance", "--force"], 1)["error"]["code"],
        "NOT_FOUND"
    );
    for mirror_id in ["bmclapi", "mojang"] {
        cli.core_call(
            "config.set_mirror_enabled",
            json!({"mirror_id": mirror_id, "enabled": false}),
            0,
        );
    }
    assert_eq!(
        cli.run(&["launch", "sample", "--force"], 1)["error"]["code"],
        "PAUSED_NO_MIRROR"
    );
    assert!(cli.run(&["inspect", "sample", "--compact"], 0)["result"].is_string());
    let snapshot = cli.core_call("snapshot.create", json!({"instance_id": "sample"}), 0);
    assert!(snapshot["result"]["snapshot_id"].is_string());
    assert!(
        cli.run(&["search", "钠", "--local-only", "--limit", "10"], 0)["result"]
            .as_array()
            .unwrap()
            .iter()
            .any(|result| result.to_string().to_lowercase().contains("sodium"))
    );
    assert!(cli.data.join("instances/sample/instance.toml").is_file());
}

#[test]
fn l2_confirmation_survives_process_exit_and_is_one_time() {
    let cli = Cli::new();
    let initial = r#"{"id":"sample","name":"Sample","mc_version":"1.21.1","hooks":{"pre_launch":"echo hello","post_exit":""}}"#;
    let prompt = cli.run(&["call", "instance.create", "--json", initial], 3);
    assert_eq!(prompt["error"]["code"], "CONFIRMATION_REQUIRED");
    let token = prompt["error"]["hint"]
        .as_str()
        .unwrap()
        .split_once("confirm_token=")
        .unwrap()
        .1
        .split('，')
        .next()
        .unwrap();
    let reordered = r#"{"hooks":{"post_exit":"","pre_launch":"echo hello"},"mc_version":"1.21.1","name":"Sample","id":"sample"}"#;
    let args = [
        "call",
        "instance.create",
        "--json",
        reordered,
        "--confirm-token",
        token,
    ];
    assert_eq!(
        cli.run(&args, 0)["result"]["hooks"]["pre_launch"],
        "echo hello"
    );
    assert_eq!(cli.run(&args, 2)["error"]["code"], "INVALID_PARAMS");
}

#[test]
fn offline_critical_operations_require_desktop_and_leave_files_intact() {
    let cli = Cli::new();
    cli.create();
    let world = cli.data.join("instances/sample/saves/World");
    fs::create_dir_all(&world).unwrap();
    fs::write(world.join("level.dat"), "save contents").unwrap();
    assert_eq!(
        cli.run(&["saves", "list", "sample"], 0)["result"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(cli.run(&["saves", "backup", "sample", "World"], 0)["result"].is_object());
    for args in [
        &["instance", "delete", "sample"][..],
        &["saves", "delete", "sample", "World"],
        &["call", "ai.fork"],
        &["events", "--topic", "mc.log_batch"],
    ] {
        assert_eq!(
            cli.run(args, 4)["error"]["code"],
            "GUI_NOT_CONNECTED",
            "{args:?}"
        );
    }
    assert_eq!(
        fs::read_to_string(world.join("level.dat")).unwrap(),
        "save contents"
    );
}

#[test]
fn workspace_log_and_crash_use_real_instance_files() {
    let cli = Cli::new();
    cli.create();
    let instance = cli.data.join("instances/sample");
    let logs = instance.join(".dmc/game_logs");
    fs::create_dir_all(&logs).unwrap();
    fs::write(
        logs.join("run_01.log"),
        "first\n--accessToken private-test-token-123\nlast\n",
    )
    .unwrap();
    let log = cli.run(&["log", "run_01", "--instance", "sample", "--tail", "2"], 0);
    let lines = log["result"]["lines"].as_array().unwrap();
    assert_eq!(lines.len(), 2);
    assert!(!lines[0].to_string().contains("private-test-token-123"));
    assert_eq!(lines[1], "last");

    assert!(cli.run(&["crash", "sample", "--run-id", "run_01"], 0)["result"].is_object());
    assert_eq!(
        cli.run(&["stop", "missing_run"], 1)["error"]["code"],
        "PROCESS_NOT_FOUND"
    );
    let params =
        json!({"instance_id":"sample", "rel_path":"config/../../escape", "text":"blocked"});
    assert_eq!(
        cli.core_call("workspace.write", params, 1)["error"]["code"],
        "SANDBOX_VIOLATION"
    );
}

#[test]
fn async_instance_list_matches_core_order_and_corrupt_instance_error() {
    let cli = Cli::new();
    for id in ["z-list", "a-list"] {
        cli.core_call(
            "instance.create",
            json!({"id":id,"name":id,"mc_version":"1.21.1"}),
            0,
        );
    }
    let open = || {
        dmc_core::AppCore::open(dmc_core::storage::FsPaths::from_roots(
            cli.app.clone(),
            cli.data.clone(),
        ))
        .unwrap()
    };
    let expected = open().list_instances().unwrap();
    assert_eq!(expected[0].id, "a-list");
    assert_eq!(cli.run(&["instance", "list"], 0)["result"], json!(expected));

    fs::write(cli.data.join("instances/a-list/instance.toml"), b"[broken").unwrap();
    let expected = open().list_instances().unwrap_err();
    assert_eq!(cli.run(&["instance", "list"], 2)["error"], json!(expected));
}

#[test]
fn inspection_manifest_fallback_override_and_corrupt_errors() {
    let cli = Cli::new();
    cli.create();
    let java = || {
        let report = cli.run(&["inspect", "sample"], 0);
        report["result"]["environment"]
            .as_array()
            .unwrap()
            .iter()
            .find(|node| node["mod_id"] == "java")
            .unwrap()["version"]
            .clone()
    };
    assert_eq!(java(), "21");
    let manifest = cli.data.join("pool/versions/1.21.1/1.21.1.json");
    fs::create_dir_all(manifest.parent().unwrap()).unwrap();
    fs::write(&manifest, br#"{"id":"1.21.1","mainClass":"example.Main","javaVersion":{"component":"test","majorVersion":25}}"#).unwrap();
    assert_eq!(java(), "25");
    fs::write(&manifest, b"{bad").unwrap();
    let err = &cli.run(&["inspect", "sample"], 2)["error"];
    assert_eq!(err["code"], "INVALID_PARAMS");
    assert!(err["message"].as_str().unwrap().contains("JSON error"));
    let crash = cli.core_call("crash.analyze", json!({"instance_id":"sample"}), 2);
    assert_eq!(&crash["error"], err);
}
