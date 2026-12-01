//! Offline preflight contracts using real temporary instances, local ZIPs and injected host samples.

use serde_json::{json, Value};
use std::{
    fs,
    io::{Cursor, Write},
    path::Path,
};
use tokio_util::sync::CancellationToken;

use super::*;
use crate::content::inspector::{inspect_instance, InspectInstanceRequest};
use crate::java::{HostOs, HostPlatform};
use crate::mc::{loaders::patch_cache, SharedPool};
use crate::storage::FsPaths;
use crate::{
    AppCore, ErrorCode, GameSpec, InstanceConfig, JavaMode, JavaRuntimeInfo, LoaderKind,
    LoaderProfilePatch, TargetArch,
};

fn host() -> PreflightHost {
    PreflightHost {
        platform: HostPlatform::new(HostOs::Linux, TargetArch::X86_64),
        physical_mib: Some(8192),
        rosetta: Rosetta::NotApplicable,
        probed_runtimes: Vec::new(),
        inherited_java_options: false,
    }
}

fn instance() -> InstanceConfig {
    InstanceConfig::new(
        "pack",
        "测试",
        "2025-01-01",
        GameSpec {
            mc_version: "26.1".into(),
            loader: LoaderKind::Fabric,
            loader_version: "1.0".into(),
        },
    )
}

fn jar(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for &(name, data) in entries {
        writer
            .start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        writer.write_all(data).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

fn fabric(meta: Value) -> Vec<u8> {
    jar(&[("fabric.mod.json", &serde_json::to_vec(&meta).unwrap())])
}

fn render_findings(dir: &Path) -> Vec<PreflightFinding> {
    let inspection = inspect_instance(&InspectInstanceRequest {
        mods_dir: dir.into(),
        mc_version: "26.1".into(),
        loader: LoaderKind::Fabric,
        java_major: 25,
        loader_version: "1.0".into(),
        budget: Default::default(),
    })
    .unwrap();
    let mut findings = Vec::new();
    render::check(
        LoaderKind::Fabric,
        &inspection,
        &jar::layers(&inspection),
        &[],
        &mut findings,
    );
    findings
}

#[test]
fn wire_request_rejects_ambiguous_targets_and_untrusted_samples() {
    for value in [
        json!({}),
        json!({"instance_id":"x","clone_id":"y"}),
        json!({"instance_id":"x","host_override":{}}),
        json!({"clone_id":"x","java_path":"elsewhere"}),
    ] {
        assert!(serde_json::from_value::<PreflightRequest>(value).is_err());
    }
    assert!(
        serde_json::from_value::<PreflightRequest>(json!({"instance_id":"x","run_id":"run"}))
            .is_ok()
    );
    let schema = serde_json::to_value(schemars::schema_for!(PreflightRequest)).unwrap();
    let branches = schema["anyOf"].as_array().unwrap();
    assert_eq!(branches.len(), 2);
    for (branch, id) in branches.iter().zip(["instance_id", "clone_id"]) {
        assert_eq!(branch["required"], json!([id]));
        assert_eq!(branch["additionalProperties"], false);
    }
    assert!(!schema.to_string().contains("host_override"));
}

#[test]
fn renderer_identity_uses_markers_or_declared_alias_then_filename_as_hint() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::write(
        dir.join("engine.jar"),
        fabric(json!({"id":"renderer","version":"0.6","provides":["sodium"]})),
    )
    .unwrap();
    fs::write(dir.join("OptiFine-any.jar"), jar(&[("readme", b"text")])).unwrap();
    let check = || {
        render_findings(dir)
            .into_iter()
            .find(|f| f.code == "RENDERER_STACK_CONFLICT")
    };
    assert_eq!(check().unwrap().confidence, Confidence::Possible);
    fs::write(
        dir.join("shuffled.jar"),
        jar(&[("net/optifine/Config.class", b"")]),
    )
    .unwrap();
    let hit = check().unwrap();
    assert_eq!(hit.confidence, Confidence::Confirmed);
    assert!(hit
        .evidence
        .iter()
        .any(|r| r.relative_path == "mods/shuffled.jar"));
    fs::rename(dir.join("shuffled.jar"), dir.join("shuffled.jar.disabled")).unwrap();
    fs::remove_file(dir.join("OptiFine-any.jar")).unwrap();
    assert!(check().is_none());
}

#[test]
fn old_sodium_requires_bridge_for_consumer_and_integrated_renderer_reports_stale_bridge() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let put = |name, meta| fs::write(dir.join(name), fabric(meta)).unwrap();
    put("sodium.jar", json!({"id":"sodium","version":"0.5.9"}));
    assert_eq!(render_findings(dir)[0].severity, Severity::Advisory);
    put(
        "consumer.jar",
        json!({"id":"consumer","version":"1","depends":{"indium":"*"}}),
    );
    assert_eq!(render_findings(dir)[0].confidence, Confidence::Confirmed);
    put(
        "bridge.jar",
        json!({"id":"indium","version":"1","depends":{"sodium":"<0.6"}}),
    );
    assert!(render_findings(dir).is_empty());
    put("sodium.jar", json!({"id":"sodium","version":"0.6.10"}));
    let hits = render_findings(dir);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].code, "INDIUM_STALE");
    fs::remove_file(dir.join("sodium.jar")).unwrap();
    put("embeddium.jar", json!({"id":"embeddium","version":"1"}));
    assert_eq!(render_findings(dir)[0].code, "INDIUM_STALE");
}

#[test]
fn heap_last_assignment_units_overflow_and_collector_switches() {
    let mut cfg = instance();
    cfg.runtime.extra_jvm_args = [
        "-XmxBAD",
        "-Xmx${resolution_width}m",
        "-XX:+UseSerialGC",
        "-XX:+UseG1GC",
        "-XX:-UseSerialGC",
    ]
    .map(str::to_owned)
    .into();
    cfg.runtime.window_width = 6500;
    let mut findings = Vec::new();
    let heap = heap::heap(&cfg, None, None, 0, &host(), &mut findings);
    assert_eq!(heap.xmx_mib, Some(6500));
    assert_eq!(heap.active_collectors, ["UseG1GC"]);
    assert_eq!(findings[0].code, "HEAP_LOW_HEADROOM");
    cfg.runtime
        .extra_jvm_args
        .push("-Xmx18446744073709551615g".into());
    let heap = heap::heap(&cfg, None, None, 0, &host(), &mut findings);
    assert_eq!(heap.xmx_mib, None);
    assert_eq!(findings.last().unwrap().code, "HEAP_SIZE_INVALID");
}

#[test]
fn custom_java_is_unverified_without_probe_and_rosetta_depends_on_game_and_architecture() {
    let mut cfg = instance();
    cfg.runtime.java_mode = JavaMode::Custom;
    let tmp = tempfile::tempdir().unwrap();
    let java_bin = tmp.path().join("fixture-java");
    fs::write(&java_bin, b"cached probe fixture").unwrap();
    cfg.runtime.java_path = java_bin.to_str().unwrap().into();
    let mut sample = host();
    sample.platform = HostPlatform::new(HostOs::MacOs, TargetArch::Arm64);
    sample.rosetta = Rosetta::Missing;
    let java = jvm::runtime(&cfg, None, &sample, &mut Vec::new(), &mut Vec::new()).unwrap();
    assert_eq!(java.selected_major, None);
    assert_eq!(java.source, "unverified");
    sample.probed_runtimes.push(JavaRuntimeInfo {
        path: fs::canonicalize(&java_bin).unwrap(),
        arch: TargetArch::X86_64,
        major_version: 8,
        full_version: "8.2".into(),
        vendor: String::new(),
        managed_by_dmc: false,
    });
    cfg.game.mc_version = "1.18.2".into();
    let mut findings = Vec::new();
    let java = jvm::runtime(&cfg, None, &sample, &mut Vec::new(), &mut findings).unwrap();
    assert_eq!(java.selected_major, Some(8));
    assert_eq!(findings[0].code, "ROSETTA_MISSING");
    sample.rosetta = Rosetta::Unknown;
    let mut gaps = Vec::new();
    jvm::runtime(&cfg, None, &sample, &mut gaps, &mut Vec::new()).unwrap();
    assert!(gaps.iter().any(|g| g == "rosetta"));
}

#[test]
fn custom_java_alias_uses_canonical_cached_probe_without_execution() {
    let tmp = tempfile::tempdir().unwrap();
    fs::create_dir(tmp.path().join("bin")).unwrap();
    let java = tmp.path().join("java.exe");
    fs::write(&java, b"not executable").unwrap();
    let mut cfg = instance();
    cfg.runtime.java_mode = JavaMode::Custom;
    cfg.runtime.java_path = tmp.path().join("bin/../java.exe").to_str().unwrap().into();
    let mut sample = host();
    sample.probed_runtimes.push(JavaRuntimeInfo {
        path: java.canonicalize().unwrap(),
        arch: TargetArch::X86_64,
        major_version: 21,
        full_version: "21".into(),
        vendor: String::new(),
        managed_by_dmc: false,
    });
    let result = jvm::runtime(&cfg, None, &sample, &mut Vec::new(), &mut Vec::new()).unwrap();
    assert_eq!(result.source, "custom_probe");
}

#[tokio::test]
async fn app_core_uses_local_metadata_groups_and_nested_locations() {
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("data");
    let core = AppCore::open(FsPaths::from_roots(tmp.path().join("app"), &data)).unwrap();
    let mut cfg = instance();
    cfg.runtime.extra_jvm_args = vec!["-Xmx10g".into(), "-XX:+UseG1GC".into()];
    core.create_instance(&cfg).await.unwrap();
    let pool = SharedPool::from_data_root(&data);
    let path = pool.version_json_path("26.1").unwrap();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, json!({"id":"26.1","mainClass":"Main","javaVersion":{"majorVersion":25,"component":"component"},
        "arguments":{"jvm":["-Xmx8g","-XX:+UseSerialGC"],"game":[]}}).to_string()).unwrap();
    patch_cache::write(
        &pool,
        "26.1",
        &LoaderProfilePatch {
            loader: LoaderKind::Fabric,
            loader_version: "1.0".into(),
            main_class: "Main".into(),
            libraries: vec![],
            extra_jvm_args: vec!["-Xmx9g".into(), "-Xms1g".into()],
            extra_game_args: vec![],
            recommended_companion_mods: vec![],
        },
    )
    .await
    .unwrap();
    let root = data.join("instances/pack");
    let mods = root.join("mods");
    fs::create_dir_all(&mods).unwrap();
    let leaf = fabric(json!({"id":"leaf","version":"1"}));
    fs::write(mods.join("leaf.jar"), &leaf).unwrap();
    fs::write(
        mods.join("outer.jar"),
        jar(&[
            (
                "fabric.mod.json",
                br#"{"id":"container","version":"1","jars":[{"file":"nest/leaf.jar"}]}"#,
            ),
            ("nest/leaf.jar", &leaf),
        ]),
    )
    .unwrap();
    fs::write(mods.join("empty.jar"), []).unwrap();
    fs::write(mods.join("damaged.jar"), b"PK").unwrap();
    fs::write(
        mods.join("descriptor.jar"),
        jar(&[("fabric.mod.json", b"!")]),
    )
    .unwrap();
    fs::create_dir_all(root.join("logs")).unwrap();
    fs::write(
        root.join("logs/latest.log"),
        "[main/ERROR] Ticking entity example.Fixture at 42, 64, 2\n".repeat(500),
    )
    .unwrap();
    let request = PreflightRequest {
        instance_id: Some("pack".into()),
        host_override: Some(host()),
        ..Default::default()
    };
    let report = core
        .preflight(request, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(report.java.required_major, Some(25));
    assert_eq!(report.heap.xmx_mib, Some(10240));
    assert_eq!(report.heap.xms_mib, Some(1024));
    for code in [
        "HEAP_EXCEEDS_HOST",
        "GC_COLLECTOR_CONFLICT",
        "JAR_ZERO_BYTE",
        "JAR_INVALID_ZIP",
        "JAR_MALFORMED_DESCRIPTOR",
        "DUPLICATE_MOD_ID",
    ] {
        assert!(
            report.findings.iter().any(|f| f.code == code),
            "{code}: {:?}",
            report.findings
        );
    }
    let dup = report
        .findings
        .iter()
        .find(|f| f.code == "DUPLICATE_MOD_ID")
        .unwrap();
    assert!(dup
        .evidence
        .iter()
        .any(|e| e.relative_path == "mods/outer.jar!/nest/leaf.jar"));
    assert_eq!(report.log_groups[0].count, 500);
}

#[tokio::test]
async fn target_ownership_is_checked_before_file_reads() {
    let tmp = tempfile::tempdir().unwrap();
    let core = AppCore::open(FsPaths::from_roots(
        tmp.path().join("app"),
        tmp.path().join("data"),
    ))
    .unwrap();
    core.create_instance(&instance()).await.unwrap();
    let clone_id = core.create_instance_clone("pack").await.unwrap().clone_id;
    core.db()
        .unwrap()
        .insert_run_starting("run", "pack", Some(&clone_id))
        .unwrap();
    for id in ["pack", "missing-instance"] {
        let req = PreflightRequest {
            instance_id: Some(id.into()),
            run_id: Some("run".into()),
            ..Default::default()
        };
        assert_eq!(
            core.preflight(req, CancellationToken::new())
                .await
                .unwrap_err()
                .code,
            ErrorCode::SandboxViolation
        );
    }
    let req = PreflightRequest {
        clone_id: Some(clone_id.clone()),
        run_id: Some("run".into()),
        ..Default::default()
    };
    let report = core.preflight(req, CancellationToken::new()).await.unwrap();
    assert_eq!(report.target.clone_id, Some(clone_id));
    assert_eq!(report.target.instance_id, "pack");
}

#[test]
fn shader_renderer_compatibility_uses_release_constraints() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::write(
        dir.join("iris.jar"),
        fabric(json!({"id":"iris","version":"1.6","depends":{"sodium":"<0.6"}})),
    )
    .unwrap();
    fs::write(
        dir.join("renderer.jar"),
        fabric(json!({"id":"sodium","version":"0.6.1"})),
    )
    .unwrap();
    let hits = render_findings(dir);
    assert!(hits
        .iter()
        .any(|hit| hit.code == "RENDERER_STACK_CONFLICT" && hit.subjects == ["iris", "sodium"]));
    fs::write(
        dir.join("iris.jar"),
        fabric(json!({"id":"iris","version":"1.8.3","depends":{"sodium":">=0.6"}})),
    )
    .unwrap();
    assert!(render_findings(dir).is_empty());
}
