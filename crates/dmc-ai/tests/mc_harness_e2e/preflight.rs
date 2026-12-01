//! Compare offline preflight evidence, deterministic host checks and the model's bounded projection.

use std::{collections::BTreeSet, fmt::Write, fs};

use dmc_core::{
    content::preflight::{PreflightHost, PreflightRequest, Rosetta},
    java::{HostOs, HostPlatform},
    mc::SharedPool,
    CallRequest, CommandDispatcher, DispatchChannel, JavaMode, JavaRuntimeInfo, TargetArch,
};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use crate::{
    fixture::{jar, stored_zip, Harness, INSTANCE},
    sse::Server,
};

async fn seed(h: &Harness) {
    let mut cfg = h.core.load_instance(INSTANCE).unwrap();
    let pool = SharedPool::from_data_root(&h.core.paths().unwrap().data_root);
    let version = pool.version_json_path(&cfg.game.mc_version).unwrap();
    fs::create_dir_all(version.parent().unwrap()).unwrap();
    fs::write(version,json!({"id":cfg.game.mc_version,"mainClass":"fixture.Main","javaVersion":{"majorVersion":21,"component":"fixture-runtime"}}).to_string()).unwrap();
    cfg.runtime.java_mode = JavaMode::Custom;
    let java = h.root.join("fixture-java");
    fs::write(&java, b"metadata-only Java fixture").unwrap();
    cfg.runtime.java_path = java.to_str().unwrap().into();
    cfg.runtime.extra_jvm_args = ["-Xmx65536g", "-XX:+UseG1GC", "-XX:+UseZGC"]
        .map(String::from)
        .into();
    h.core.save_instance(&mut cfg).await.unwrap();
    let mods = h.root.join("mods");
    fs::create_dir_all(&mods).unwrap();
    fs::write(
        mods.join("renderer.jar"),
        stored_zip(&[("net/optifine/Config.class", b"")]),
    )
    .unwrap();
    for (file, meta) in [
        ("sodium.jar", json!({"id":"sodium","version":"0.5.9"})),
        (
            "consumer.jar",
            json!({"id":"consumer","version":"1","depends":{"indium":"*"}}),
        ),
        ("a.jar", json!({"id":"dupe","version":"1"})),
        ("b.jar", json!({"id":"dupe","version":"2"})),
        (
            "lookalike.jar.disabled",
            json!({"id":"embeddium","version":"1"}),
        ),
    ] {
        jar(&mods.join(file), meta);
    }
    fs::write(mods.join("truncated.jar"), b"PK\x03\x04").unwrap();
    // Enough located findings of the same type to require a full artifact without
    // inflating the number of distinct codes in the compact projection.
    for i in 0..50 {
        fs::write(mods.join(format!("empty-{i}.jar")), []).unwrap();
    }
    let mut log = String::new();
    for n in 0..500 {
        writeln!(log, "[01:{:02}:{:02}] [Worker-{n}/ERROR] [a.machine]: Error ticking reactor at ({n}, -{n}, 4) counter={n}", n / 60, n % 60).unwrap();
    }
    log.push_str("[main/ERROR]: Mixin apply failed phase DEFAULT gear.mixins.json:Move -> game.Player\norg.spongepowered.asm.mixin.MixinApplyError: failed\nCaused by: gear.InjectException: missing field\n\tat gear.Hook.inject(Hook.java:53)\n");
    fs::create_dir_all(h.root.join("logs")).unwrap();
    fs::write(h.root.join("logs/latest.log"), log).unwrap();
    fs::write(
        h.root.join("hs_err_pid1234.log"),
        "# SIGSEGV in fixture_driver\n",
    )
    .unwrap();
}

async fn offline(h: &Harness) -> Value {
    CommandDispatcher::new((*h.core).clone(), DispatchChannel::OfflineCli)
        .dispatch(
            CallRequest {
                command: "mc.preflight".into(),
                params: json!({"instance_id": INSTANCE}),
                confirm_token: None,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap()
}

fn codes(report: &Value) -> BTreeSet<&str> {
    report["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["code"].as_str().unwrap())
        .collect()
}

#[tokio::test]
async fn offline_report_binds_each_diagnosis_to_its_source() {
    let h = Harness::new().await;
    seed(&h).await;
    assert!(h.core.config_snapshot().await.ai_profiles.is_empty());
    let r = offline(&h).await;
    assert_eq!(r["schema_version"], 1);
    let has = codes(&r);
    for code in [
        "RENDERER_STACK_CONFLICT",
        "FRAPI_BRIDGE_MISSING",
        "GC_COLLECTOR_CONFLICT",
        "JAR_ZERO_BYTE",
        "JAR_INVALID_ZIP",
        "DUPLICATE_MOD_ID",
    ] {
        assert!(has.contains(code), "missing {code}: {has:?}");
    }
    let findings = r["findings"].as_array().unwrap();
    let finding = |code| findings.iter().find(|f| f["code"] == code).unwrap();
    assert_eq!(
        finding("RENDERER_STACK_CONFLICT")["subjects"],
        json!(["optifine", "sodium"])
    );
    assert_eq!(
        findings
            .iter()
            .filter(|f| f["code"] == "RENDERER_STACK_CONFLICT")
            .count(),
        1
    );
    assert_eq!(finding("FRAPI_BRIDGE_MISSING")["confidence"], "confirmed");
    let paths: BTreeSet<_> = finding("DUPLICATE_MOD_ID")["evidence"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["relative_path"].as_str().unwrap())
        .collect();
    assert_eq!(paths, BTreeSet::from(["mods/a.jar", "mods/b.jar"]));
    assert_eq!(
        finding("JAR_INVALID_ZIP")["evidence"][0]["relative_path"],
        "mods/truncated.jar"
    );
    assert!(!r.to_string().contains("lookalike"));
    let groups = r["log_groups"].as_array().unwrap();
    let ticks: Vec<_> = groups.iter().filter(|g| g["kind"] == "tick").collect();
    assert_eq!(ticks.len(), 1);
    assert_eq!(ticks[0]["count"], 500);
    assert_eq!(ticks[0]["first_line"], 1);
    assert_eq!(ticks[0]["last_line"], 500);
    assert_eq!(ticks[0]["sources"], json!(["logs/latest.log"]));
    let mixin = groups.iter().find(|g| g["kind"] == "mixin").unwrap();
    assert_eq!(mixin["first_line"], 501);
    assert_eq!(mixin["last_line"], 504);
    assert!(mixin["cause_chain"]
        .to_string()
        .contains("gear.InjectException"));
    assert_eq!(mixin["frames"], json!(["gear.Hook.inject"]));
    assert!(groups
        .iter()
        .any(|g| g["kind"] == "native" && g["sources"] == json!(["hs_err_pid1234.log"])));

    let report = h
        .core
        .preflight(
            PreflightRequest {
                instance_id: Some(INSTANCE.into()),
                host_override: Some(PreflightHost {
                    platform: HostPlatform::new(HostOs::Linux, TargetArch::X86_64),
                    physical_mib: Some(8192),
                    rosetta: Rosetta::NotApplicable,
                    probed_runtimes: vec![JavaRuntimeInfo {
                        path: h.root.join("fixture-java").canonicalize().unwrap(),
                        major_version: 17,
                        full_version: "17.0.9".into(),
                        arch: TargetArch::X86_64,
                        vendor: "fixture".into(),
                        managed_by_dmc: false,
                    }],
                    inherited_java_options: false,
                }),
                ..Default::default()
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(report.java.required_major, Some(21));
    assert_eq!(report.java.selected_major, Some(17));
    assert!(report
        .findings
        .iter()
        .any(|f| f.code == "JAVA_MAJOR_MISMATCH"));
    assert_eq!(report.heap.xmx_mib, Some(65536 * 1024));
    assert!(report
        .findings
        .iter()
        .any(|f| f.code == "HEAP_EXCEEDS_HOST"));

    let mods = h.root.join("mods");
    jar(
        &mods.join("bridge.jar"),
        json!({"id":"indium","version":"1","depends":{"sodium":"<0.6"}}),
    );
    assert!(!codes(&offline(&h).await).contains("FRAPI_BRIDGE_MISSING"));
    jar(
        &mods.join("sodium.jar"),
        json!({"id":"sodium","version":"0.6.10"}),
    );
    let integrated = offline(&h).await;
    assert!(codes(&integrated).contains("INDIUM_STALE"));
    assert!(!codes(&integrated).contains("FRAPI_BRIDGE_MISSING"));
    fs::remove_file(mods.join("bridge.jar")).unwrap();
    let integrated = offline(&h).await;
    assert!(
        codes(&integrated).is_disjoint(&BTreeSet::from(["INDIUM_STALE", "FRAPI_BRIDGE_MISSING"]))
    );
}

#[tokio::test]
async fn zip_entry_budget_accepts_4096_and_rejects_4097() {
    let h = Harness::new().await;
    let mods = h.root.join("mods");
    fs::create_dir_all(&mods).unwrap();
    let names: Vec<_> = (0..4096).map(|i| format!("asset/{i}")).collect();
    let mut entries = vec![(
        "fabric.mod.json",
        br#"{"id":"boundary","version":"1"}"#.as_slice(),
    )];
    entries.extend(names.iter().map(|s| (s.as_str(), b"".as_slice())));
    fs::write(mods.join("limit.jar"), stored_zip(&entries[..4096])).unwrap();
    assert!(!codes(&offline(&h).await).contains("JAR_SCAN_BUDGET_EXCEEDED"));
    fs::write(mods.join("limit.jar"), stored_zip(&entries)).unwrap();
    let report = offline(&h).await;
    assert!(codes(&report).contains("JAR_SCAN_BUDGET_EXCEEDED"));
    assert!(!codes(&report).contains("JAR_INVALID_ZIP"));
}

#[tokio::test]
async fn model_receives_same_finding_codes_in_a_two_kib_summary() {
    let h = Harness::new().await;
    seed(&h).await;
    assert!(h.core.config_snapshot().await.ai_profiles.is_empty());
    let report = offline(&h).await;
    let server = Server::start().await;
    h.connect(&server).await;
    let response = h
        .tool(
            &server,
            "diagnostics",
            "check",
            "mc.preflight",
            json!({"instance_id":INSTANCE}),
        )
        .await;
    let summary = response.get("summary").unwrap_or(&response);
    assert!(serde_json::to_vec(&response).unwrap().len() <= 2048);
    assert_eq!(summary["status"], "OK");
    assert_eq!(codes(summary), codes(&report));
    assert_eq!(
        summary["finding_count"],
        report["findings"].as_array().unwrap().len()
    );
    let artifact = summary["artifact_id"].as_str().unwrap();
    let page = h
        .core
        .artifact_store()
        .unwrap()
        .read_artifact_page_filtered("diagnostics", artifact, 0, 1, Some("mods/empty-49.jar"))
        .unwrap();
    assert!(page.total_lines >= 1);
}
