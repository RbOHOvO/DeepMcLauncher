//! 使用现场构建的 ZIP 夹具覆盖 JAR 扫描与模组关系校验。

use std::io::{Cursor, Write};
use std::path::Path;

use serde_json::{json, Value};
use tempfile::tempdir;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

use crate::security::Redactor;
use crate::traits::ReadOnlyZipIndex;

use super::*;

fn jar<'a>(entries: impl IntoIterator<Item = (&'a str, &'a [u8])>) -> Vec<u8> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    for (name, bytes) in entries {
        zip.start_file(name, options).unwrap();
        zip.write_all(bytes).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

fn fabric(meta: Value, extra: &[(&str, &[u8])]) -> Vec<u8> {
    let meta = serde_json::to_vec(&meta).unwrap();
    jar(std::iter::once(("fabric.mod.json", meta.as_slice())).chain(extra.iter().copied()))
}

fn request(path: &Path, loader: LoaderKind) -> InspectInstanceRequest {
    InspectInstanceRequest {
        mods_dir: path.into(),
        mc_version: "1.21.1".into(),
        java_major: 21,
        loader,
        loader_version: "0.16.9".into(),
        budget: JarScanBudgetConfig::default(),
    }
}

fn write(dir: &Path, name: &str, bytes: &[u8]) {
    fs::write(dir.join(name), bytes).unwrap();
}

#[test]
fn fabric_tree_resolves_nested_mods_and_aliases_until_depth_three() {
    let level3 = fabric(
        json!({"id":"fabric-renderer", "version":"2.0.0", "provides":["renderer-alias"]}),
        &[("com/simibubi/create/internal/Renderer.class", b"")],
    );
    let level2 = fabric(
        json!({"id":"fabric-middle", "version":"1", "jars":[{"file":"nested/deep.jar"}]}),
        &[("nested/deep.jar", &level3)],
    );
    let level1 = fabric(
        json!({"id":"fabric-base", "version":"1", "jars":[{"file":"nested/middle.jar"}]}),
        &[("nested/middle.jar", &level2)],
    );
    let root = fabric(
        json!({"id":"fabric-api", "version":"0.102.0+1.21.1", "jars":[{"file":"nested/base.jar"}],
               "depends":{"fabric-base":"*", "fabric-renderer":">=2", "renderer-alias":["1", "2.0.0"]}}),
        &[
            ("nested/base.jar", &level1),
            ("net/minecraft/client/Client.class", b""),
        ],
    );
    let dir = tempdir().unwrap();
    write(dir.path(), "fabric-api.jar", &root);
    let report = inspect_instance(&request(dir.path(), LoaderKind::Fabric)).unwrap();
    assert_eq!(report.summary.error_count, 0, "{:?}", report.anomalies);
    assert_eq!(report.summary.active_mod_count, 4);
    let level2 = &report.outer_jars[0].nested_mods[0].nested_mods[0];
    let leaf = &level2.nested_mods[0];
    assert_eq!(leaf.depth, 3);
    assert_eq!(leaf.parent_jar.as_ref(), Some(&level2.source));
    assert_eq!(report.package_index[0].mod_id, "fabric-api");
    assert_eq!(
        report.package_index[0].top_level_packages,
        ["com.simibubi.create"]
    );
}

#[test]
fn excessive_depth_entries_and_bytes_classify_the_root_as_corrupted() {
    let dir = tempdir().unwrap();
    let mut nested = fabric(json!({"id":"leaf","version":"1"}), &[]);
    for level in 0..4 {
        nested = fabric(
            json!({"id":format!("node-{level}"),"version":"1","jars":["child.jar"]}),
            &[("child.jar", &nested)],
        );
    }
    write(dir.path(), "depth.jar", &nested);
    let names: Vec<_> = (0..=MAX_TREE_ENTRIES).map(|i| format!("{i}.txt")).collect();
    let many = jar(names.iter().map(|name| (name.as_str(), b"".as_slice())));
    write(dir.path(), "entries.jar", &many);
    let report = inspect_instance(&request(dir.path(), LoaderKind::Fabric)).unwrap();
    assert_eq!(report.summary.error_count, 2);
    assert_eq!(report.summary.active_mod_count, 0);
    assert!(report
        .outer_jars
        .iter()
        .all(|root| root.classification == JarClassification::CorruptedJar));
    let errors = serde_json::to_string(&report.anomalies).unwrap();
    assert_eq!(errors.matches("CORRUPTED_JAR").count(), 2);
    assert!(errors.contains("嵌套深度") && errors.contains("累计条目"));

    let dir = tempdir().unwrap();
    let child = fabric(
        json!({"id":"child","version":"1","name":"z".repeat(2_000)}),
        &[],
    );
    let parent = fabric(
        json!({"id":"parent","version":"1","jars":["child.jar"]}),
        &[("child.jar", &child)],
    );
    write(dir.path(), "parent.jar", &parent);
    let mut req = request(dir.path(), LoaderKind::Fabric);
    req.budget.max_read_bytes = 1_000;
    let report = inspect_instance(&req).unwrap();
    assert_eq!(
        report.outer_jars[0].classification,
        JarClassification::CorruptedJar
    );
    assert!(report.outer_jars[0]
        .error
        .as_deref()
        .unwrap()
        .contains("树内累计字节"));
    req.budget.max_read_bytes = MAX_TREE_READ_BYTES;
    req.budget.max_entries = 2;
    assert!(inspect_instance(&req).unwrap().outer_jars[0]
        .error
        .as_deref()
        .unwrap()
        .contains("累计条目"));
}

#[test]
fn zip_normalizes_names_and_rejects_unsafe_nested_paths_and_large_descriptors() {
    let bytes = jar([
        ("./META-INF\\mods.toml", b"12345".as_slice()),
        ("com/example/Test.class", b"".as_slice()),
        ("javax/example/Test.class", b"".as_slice()),
    ]);
    let zip = BudgetedZipIndex::new(
        Cursor::new(bytes),
        JarScanBudget::new(JarScanBudgetConfig::default()),
    )
    .unwrap();
    assert!(zip.contains_entry("/META-INF/mods.toml"));
    assert_eq!(
        zip.read_entry_bytes("META-INF/mods.toml", 5).unwrap(),
        b"12345"
    );
    assert!(zip
        .read_entry_bytes("META-INF/mods.toml", 4)
        .unwrap_err()
        .message
        .contains("JAR_BUDGET_EXCEEDED"));
    for path in [
        "../bad.jar",
        "dir/../bad.jar",
        "C:/bad.jar",
        "/bad.jar",
        "\\bad.jar",
    ] {
        assert!(zip.read_nested_jar_bytes(path).is_err(), "{path}");
    }
    assert_eq!(zip.collect_top_level_packages(), ["com.example"]);
}

#[test]
fn quilt_accepts_fabric_and_versioned_provides_while_wrong_and_unknown_stay_distinct() {
    let dir = tempdir().unwrap();
    let quilt = br#"{"quilt_loader":{"id":"quilt-mod","version":"1","metadata":{"name":"Quilt"},
        "provides":["quilt-alias",{"id":"shim","version":"2.1"}],
        "depends":["fabric-mod",{"id":"fabricloader","versions":">=0.16"},
                  {"id":"missing-optional","optional":true}]}}"#;
    write(
        dir.path(),
        "quilt.jar",
        &jar([("quilt.mod.json", quilt.as_slice())]),
    );
    let fabric = b"{\"id\":\"fabric-mod\",\"version\":\"1\",\"name\":\"legacy\x01mod\",\"depends\":{\"shim\":[\">=2\",\"1\"]}}";
    write(
        dir.path(),
        "fabric.jar",
        &jar([("fabric.mod.json", fabric.as_slice())]),
    );
    write(
        dir.path(),
        "lib.jar",
        &jar([("example/Lib.class", b"".as_slice())]),
    );
    write(dir.path(), "ignored.jar.disabled", b"disabled");
    let report = inspect_instance(&request(dir.path(), LoaderKind::Quilt)).unwrap();
    assert_eq!(report.summary.error_count, 0, "{:?}", report.anomalies);
    assert_eq!(report.summary.active_mod_count, 2);
    assert_eq!(report.unknown_jars[0].file_name, "lib.jar");
    assert_eq!(report.disabled_jars, ["ignored.jar.disabled"]);
    assert_eq!(
        report.outer_jars[0].mods[0].display_name.as_deref(),
        Some("legacy\x01mod")
    );
    let legacy = br#"[{"modid":"legacy","version":"1","name":"Old"}]"#;
    write(
        dir.path(),
        "forge.jar",
        &jar([("mcmod.info", legacy.as_slice())]),
    );
    let report = inspect_instance(&request(dir.path(), LoaderKind::Fabric)).unwrap();
    assert!(report.anomalies.iter().any(|anomaly| matches!(
        anomaly,
        InspectionAnomaly::WrongLoader {
            detected: LoaderKind::Forge,
            expected: LoaderKind::Fabric,
            ..
        }
    )));
    assert_eq!(report.unknown_jars.len(), 1);
}

#[test]
fn forge_legacy_forms_and_neoforge_jarjar_are_parsed() {
    for entries in [
        br#"[{"modid":"legacy","version":"1","name":"Old","requiredMods":["forge"],"dependencies":["extra@[1,2)"]}]"#.as_slice(),
        br#"{"modList":[{"modid":"legacy","version":"1","name":"Old","requiredMods":["forge"],"dependencies":["extra@[1,2)"]}]}"#.as_slice(),
    ] {
        let zip = BudgetedZipIndex::new(Cursor::new(jar([("mcmod.info", entries)])), JarScanBudget::new(Default::default())).unwrap();
        let JarParseOutcome::Parsed(meta) = parse_jar_for_instance_loader(&zip, LoaderKind::Forge) else { panic!("Forge 旧描述文件未解析") };
        let module = &meta.mods[0];
        assert_eq!(module.mod_id, "legacy");
        assert_eq!(module.dependencies[0].kind, "depends");
        assert_eq!(module.dependencies[1].version_range, "[1,2)");
    }
    let dir = tempdir().unwrap();
    let inner = jar([(
        "META-INF/neoforge.mods.toml",
        b"[[mods]]\nmodId='api'\nversion='2.1'".as_slice(),
    )]);
    let outer = r#"
[[mods]]
modId = "root"
version = "${file.jarVersion}"
[[dependencies.root]]
modId = "api"
type = "required"
versionRange = "[2,3)"
ordering = "AFTER"
[[dependencies.root]]
modId = "extra"
mandatory = false
versionRange = "[9,)"
"#;
    let metadata = br#"{"jars":[{"path":"META-INF/jarjar/api.jar"}]}"#;
    write(
        dir.path(),
        "neo.jar",
        &jar([
            ("META-INF/neoforge.mods.toml", outer.as_bytes()),
            ("META-INF/jarjar/metadata.json", metadata.as_slice()),
            ("META-INF/jarjar/api.jar", inner.as_slice()),
            (
                "META-INF/MANIFEST.MF",
                b"Implementation-Version: 1.2\r\n .3\r\n",
            ),
        ]),
    );
    let report = inspect_instance(&request(dir.path(), LoaderKind::NeoForge)).unwrap();
    assert_eq!(report.summary.error_count, 0, "{:?}", report.anomalies);
    assert_eq!(report.outer_jars[0].mods[0].version, "1.2.3");
    assert_eq!(report.outer_jars[0].nested_mods[0].mods[0].mod_id, "api");
    assert_eq!(
        report.outer_jars[0].mods[0].dependencies[1].kind,
        "ordering:after"
    );
}

#[test]
fn virtual_versions_and_missing_dependency_intersections_are_reported_separately() {
    let dir = tempdir().unwrap();
    for (id, req) in [
        (
            "alpha",
            json!({"java":">=25","fabricloader":">=0.16.10","fabric-loader":"*","core":">=1 <3","forge":"*"}),
        ),
        ("beta", json!({"core":"^2.0"})),
    ] {
        write(
            dir.path(),
            &format!("{id}.jar"),
            &fabric(json!({"id":id,"version":"1","depends":req}), &[]),
        );
    }
    let report = inspect_instance(&request(dir.path(), LoaderKind::Fabric)).unwrap();
    let mut virtual_mismatches = Vec::new();
    for issue in &report.anomalies {
        match issue {
            InspectionAnomaly::VersionMismatch {
                target_mod_id,
                found,
                hint,
                ..
            } => {
                assert!(found[0].is_virtual);
                assert!(hint.contains(if target_mod_id == "java" {
                    "Java"
                } else {
                    "加载器"
                }));
                virtual_mismatches.push(target_mod_id.as_str());
            }
            InspectionAnomaly::MissingDependency {
                target_mod_id,
                is_virtual_env,
                required_by,
                intersected_range,
                ..
            } => {
                if target_mod_id == "core" {
                    assert!(!is_virtual_env);
                    assert_eq!(required_by.len(), 2);
                    assert!(intersected_range.as_ref().unwrap().matches("2.7.0"));
                    assert!(!intersected_range.as_ref().unwrap().matches("3.0.0"));
                } else {
                    assert_eq!(target_mod_id, "forge");
                    assert!(is_virtual_env);
                }
            }
            other => panic!("意外异常 {other:?}"),
        }
    }
    assert_eq!(report.summary.error_count, 4);
    assert_eq!(virtual_mismatches, ["fabricloader", "java"]);
}

#[test]
fn only_ordering_edges_create_cycles() {
    let dir = tempdir().unwrap();
    let req = request(dir.path(), LoaderKind::Forge);
    for ordering in ["NONE", "BEFORE"] {
        for (id, target) in [("aaa", "bbb"), ("bbb", "aaa")] {
            let metadata = format!("[[mods]]\nmodId='{id}'\nversion='1'\n[[dependencies.{id}]]\nmodId='{target}'\nmandatory=true\nordering='{ordering}'\nversionRange='[1,2)'");
            write(
                dir.path(),
                &format!("{id}.jar"),
                &jar([("META-INF/mods.toml", metadata.as_bytes())]),
            );
        }
        let report = inspect_instance(&req).unwrap();
        if ordering == "NONE" {
            assert_eq!(report.summary.error_count, 0);
        } else {
            let [InspectionAnomaly::OrderingCycle { cycle }] = report.anomalies.as_slice() else {
                panic!("应报告一个顺序环：{:?}", report.anomalies);
            };
            assert_eq!(
                cycle
                    .iter()
                    .map(|node| node.mod_id.as_str())
                    .collect::<Vec<_>>(),
                ["aaa", "bbb", "aaa"]
            );
        }
    }
}

#[test]
fn version_semver_maven_and_unions_have_precise_boundaries() {
    for (raw, yes, no) in [
        ("1.2.x", "1.2.15", "1.3.0"),
        ("^0.2.3", "0.2.11", "0.3"),
        ("~1.2.3", "1.2.8", "1.3"),
        (">1.0 <=2.0", "2", "1.0.0"),
        ("=0.102.0+1.21.1", "0.102+other", "0.103"),
        (">=21.1.72-beta.1 <21.1.72", "21.1.72-beta.10", "21.1.72"),
        ("x || =26.1", "25", ""),
        (r#"{"all":[[">=1 <2",">=3"],"<4"]}"#, "3.9.8.7", "4"),
    ] {
        let range = VersionRange::parse_semver(raw).unwrap();
        assert!(range.matches(yes), "{raw}: {yes}");
        assert!(no.is_empty() || !range.matches(no), "{raw}: {no}");
    }
    for (raw, yes, no) in [
        ("[1.2,2.0)", "1.2", "2.0"),
        ("(1.0,]", "26.1", "1"),
        ("[,2.0]", "2", "2.0.1"),
        ("[1.2.0]", "1.2.0+build", "1.2.1"),
        ("[1,2),[3,)", "3.1", "2.5"),
        ("[1.20.1-1.2.2a,)", "1.20.1-1.2.8", "1.20.1-1.2.1"),
        ("[1.20.1-1.2.2a,)", "1.20.1-1.2.2b", "1.20.1-1.2.2"),
        ("[1.0.0-rc2,1.0.0)", "1.0.0-rc10", "1.0.0-rc1"),
    ] {
        let range = VersionRange::parse_maven(raw).unwrap();
        assert!(range.matches(yes), "{raw}: {yes}");
        assert!(!range.matches(no), "{raw}: {no}");
    }
    assert!(VersionRange::parse_maven("1.2").unwrap().matches("1.1"));
    let left = VersionRange::parse_semver("1.2.x || >=3 <4").unwrap();
    let right = VersionRange::parse_maven("(1.2,1.4],[3.5,4)").unwrap();
    let intersection = VersionRange::intersect_all(&[left, right]).unwrap();
    assert!(intersection.matches("1.2.1") && intersection.matches("3.9"));
    assert!(!intersection.matches("1.2") && !intersection.matches("3.4.9"));
    let exact = VersionRange::parse_maven("[1.2]").unwrap();
    assert!(VersionRange::intersect(&intersection, &exact).is_none());
    let encoded = serde_json::to_string(&intersection).unwrap();
    assert_eq!(
        serde_json::from_str::<VersionRange>(&encoded).unwrap(),
        intersection
    );
}

#[test]
fn reports_conflicts_duplicates_and_a_redacted_compact_view_with_cache_hits() {
    let dir = tempdir().unwrap();
    write(
        dir.path(),
        "healthy.jar",
        &fabric(json!({"id":"healthy","version":"2"}), &[]),
    );
    let conflict = json!({"id":"repeat","version":"1","breaks":{"healthy":">=3"}});
    write(dir.path(), "one.jar", &fabric(conflict.clone(), &[]));
    write(dir.path(), "two.jar", &fabric(conflict, &[]));
    write(
        dir.path(),
        "warn.jar",
        &fabric(
            json!({"id":"warn","version":"1","breaks":{"repeat":"*"},
        "depends":{"private-marker":"*"}}),
            &[],
        ),
    );
    let req = request(dir.path(), LoaderKind::Fabric);
    let cache = InspectorCache::default();
    let first = cache.inspect(&req).unwrap();
    assert!(first
        .anomalies
        .iter()
        .any(|issue| matches!(issue, InspectionAnomaly::DuplicateModId { .. })));
    assert!(first
        .anomalies
        .iter()
        .any(|issue| matches!(issue, InspectionAnomaly::Conflict { .. })));
    let redactor = Redactor::default();
    redactor.register("test", "private-marker");
    let view = first.to_redacted_ai_compact_view(&redactor);
    assert!(view.contains("MISSING_DEPENDENCY") && view.contains("<REDACTED:test>"));
    assert_eq!(view.lines().last(), Some("健康外层模组 healthy@2"));
    assert!(!view.contains("private-marker"));
    assert!(first.to_ai_compact_view().ends_with("healthy@2"));

    let second = cache.inspect(&req).unwrap();
    assert_eq!(
        serde_json::to_value(&first).unwrap(),
        serde_json::to_value(&second).unwrap()
    );
    write(
        dir.path(),
        "healthy.jar",
        &fabric(json!({"id":"healthy","version":"999999"}), &[]),
    );
    let edited = cache.inspect(&req).unwrap();
    assert!(edited.anomalies.len() > second.anomalies.len());
}

#[cfg(unix)]
#[test]
fn symlink_mods_are_ignored() {
    let dir = tempdir().unwrap();
    write(
        dir.path(),
        "real.jar",
        &fabric(json!({"id":"real","version":"1"}), &[]),
    );
    std::os::unix::fs::symlink("real.jar", dir.path().join("linked.jar")).unwrap();
    let report = inspect_instance(&request(dir.path(), LoaderKind::Fabric)).unwrap();
    assert_eq!(report.summary.outer_jar_count, 1);
}

#[test]
fn zip64_directory_and_empty_zip_respect_the_index_boundary() {
    let empty = jar([]);
    let budget = JarScanBudget::new(Default::default());
    let empty = BudgetedZipIndex::new(Cursor::new(empty), budget).unwrap();
    assert_eq!(
        parse_jar_for_instance_loader(&empty, LoaderKind::Fabric),
        JarParseOutcome::Unknown
    );

    let mut bytes = fabric(json!({"id":"zip64","version":"1"}), &[]);
    let mut end = bytes.split_off(bytes.len() - 22);
    let size = u32::from_le_bytes(end[12..16].try_into().unwrap()) as u64;
    let start = u32::from_le_bytes(end[16..20].try_into().unwrap()) as u64;
    let record_start = bytes.len() as u64;
    let mut record = [0; 56];
    record[..4].copy_from_slice(b"PK\x06\x06");
    record[4..12].copy_from_slice(&44_u64.to_le_bytes());
    record[12..14].copy_from_slice(&45_u16.to_le_bytes());
    record[14..16].copy_from_slice(&45_u16.to_le_bytes());
    record[24..32].copy_from_slice(&1_u64.to_le_bytes());
    record[32..40].copy_from_slice(&1_u64.to_le_bytes());
    record[40..48].copy_from_slice(&size.to_le_bytes());
    record[48..56].copy_from_slice(&start.to_le_bytes());
    bytes.extend(record);
    let mut locator = [0; 20];
    locator[..4].copy_from_slice(b"PK\x06\x07");
    locator[8..16].copy_from_slice(&record_start.to_le_bytes());
    locator[16..20].copy_from_slice(&1_u32.to_le_bytes());
    bytes.extend(locator);
    end[8..20].fill(0xff);
    bytes.extend(end);

    let config = JarScanBudgetConfig {
        max_entries: 1,
        ..Default::default()
    };
    let budget = JarScanBudget::new(config);
    let zip = BudgetedZipIndex::new(Cursor::new(&bytes), budget.clone()).unwrap();
    assert!(matches!(
        parse_jar_for_instance_loader(&zip, LoaderKind::Fabric),
        JarParseOutcome::Parsed(_)
    ));
    let exceeded = BudgetedZipIndex::new(Cursor::new(&bytes), budget)
        .err()
        .unwrap();
    assert!(exceeded.message.contains("累计条目"));
}

#[test]
fn neoforge_case_insensitive_edges_mods_toml_fallback_and_unknown_java_major() {
    let dir = tempdir().unwrap();
    let neo = r#"
[[mods]]
modId = "neo_root"
version = "1.0.0"
[[dependencies.neo_root]]
modId = "opt_lib"
type = "OPTIONAL"
side = "Both"
versionRange = "[1,)"
ordering = "before"
[[dependencies.neo_root]]
modId = "bad_shader"
type = "INCOMPATIBLE"
versionRange = "[1,)"
[[dependencies.neo_root]]
modId = "server_only_dep"
type = "REQUIRED"
side = "server"
versionRange = "[1,)"
"#;
    let early_neo_mods_toml = r#"
[[mods]]
modId = "bad_shader"
version = "1.2.0"
"#;
    write(
        dir.path(),
        "neo_root.jar",
        &jar([("META-INF/neoforge.mods.toml", neo.as_bytes())]),
    );
    write(
        dir.path(),
        "early_mods_toml.jar",
        &jar([("META-INF/mods.toml", early_neo_mods_toml.as_bytes())]),
    );
    write(
        dir.path(),
        "legacy_1_12.jar",
        &jar([(
            "mcmod.info",
            br#"[{"modid":"old","version":"1"}]"#.as_slice(),
        )]),
    );
    let report = inspect_instance(&request(dir.path(), LoaderKind::NeoForge)).unwrap();
    assert!(!report.anomalies.iter().any(|a| matches!(
        a,
        InspectionAnomaly::MissingDependency { target_mod_id, .. }
            if matches!(target_mod_id.as_str(), "opt_lib" | "bad_shader" | "server_only_dep")
    )));
    assert!(report.anomalies.iter().any(|a| matches!(
        a,
        InspectionAnomaly::Conflict { target_mod_id, .. } if target_mod_id == "bad_shader"
    )));
    assert_eq!(
        report
            .anomalies
            .iter()
            .filter(|a| matches!(a, InspectionAnomaly::WrongLoader { .. }))
            .count(),
        1
    );

    let unknown_java_dir = tempdir().unwrap();
    write(
        unknown_java_dir.path(),
        "mod.jar",
        &fabric(
            json!({"id":"mod","version":"1.0","depends":{"java":">=21"}}),
            &[],
        ),
    );
    let mut unknown_java_req = request(unknown_java_dir.path(), LoaderKind::Fabric);
    unknown_java_req.java_major = 0;
    let unknown_report = inspect_instance(&unknown_java_req).unwrap();
    assert!(
        unknown_report.anomalies.is_empty(),
        "java_major=0 must not trigger false java@0 mismatch: {:?}",
        unknown_report.anomalies
    );
}

#[test]
fn shared_nested_jij_libraries_do_not_trigger_duplicate_mod_id() {
    let dir = tempdir().unwrap();
    let base_new = fabric(json!({"id":"fabric-api-base","version":"0.5.0+abc"}), &[]);
    let base_old = fabric(json!({"id":"fabric-api-base","version":"0.4.63+def"}), &[]);
    let api = fabric(
        json!({"id":"fabric-api","version":"0.136.1","jars":[{"file":"META-INF/jars/base.jar"}]}),
        &[("META-INF/jars/base.jar", &base_new)],
    );
    let sodium = fabric(
        json!({"id":"sodium","version":"0.7.3","jars":[{"file":"META-INF/jars/base.jar"}]}),
        &[("META-INF/jars/base.jar", &base_new)],
    );
    let iris = fabric(
        json!({"id":"iris","version":"1.9.6","jars":[{"file":"META-INF/jars/base.jar"}]}),
        &[("META-INF/jars/base.jar", &base_old)],
    );
    write(dir.path(), "fabric-api.jar", &api);
    write(dir.path(), "sodium.jar", &sodium);
    write(dir.path(), "iris.jar", &iris);

    let report = inspect_instance(&request(dir.path(), LoaderKind::Fabric)).unwrap();
    assert!(
        report.anomalies.is_empty(),
        "nested JiJ libraries shared across mods must not report DUPLICATE_MOD_ID: {:?}",
        report.anomalies
    );
}

#[test]
fn zero_regex_package_prefix_matches_legacy_regex_semantics() {
    let legacy = regex::Regex::new(r"^([\w$]+(?:/[\w$]+){1,2})/").unwrap();
    let samples = [
        "Foo.class",
        "single/Foo.class",
        "com/example/Test.class",
        "com/simibubi/create/internal/Renderer.class",
        "a/b/c/d/Deep.class",
        "net/foo_bar/mod$1/Main$Inner.class",
        "a1/b_2/c$3/X.class",
        "a/b/c-bad/Foo.class",
        "a/b//Foo.class",
        "a/b/c.d/Foo.class",
        "/a/b/Foo.class",
        "a//b/Foo.class",
        "a/b-bad/c/Foo.class",
        "a-bad/b/c/Foo.class",
        "a/b/c",
        "com/测试/模组/Main.class",
        "org/über/café/App.class",
        "net/minecraft/client/Client.class",
        "net/minecraftx/Extra.class",
    ];
    for sample in samples {
        let expected = legacy
            .captures(sample)
            .and_then(|caps| caps.get(1))
            .map(|m| m.as_str());
        assert_eq!(
            zip_index::extract_package_prefix(sample),
            expected,
            "mismatch for `{sample}`"
        );
    }

    let bytes = jar([
        ("META-INF/versions/17/Foo.class", b"".as_slice()),
        ("net/minecraft/client/Main.class", b"".as_slice()),
        ("com/mojang/authlib/Auth.class", b"".as_slice()),
        ("java/lang/Fake.class", b"".as_slice()),
        ("javax/xml/Fake.class", b"".as_slice()),
        ("jdk/internal/Fake.class", b"".as_slice()),
        ("sun/misc/Unsafe.class", b"".as_slice()),
        ("org/lwjgl/opengl/GL.class", b"".as_slice()),
        ("net/minecraftx/mod/Entry.class", b"".as_slice()),
        ("java2/custom/Entry.class", b"".as_slice()),
        ("a/b/c-bad/Entry.class", b"".as_slice()),
        ("com/nonclass/resource.json", b"{}".as_slice()),
    ]);
    let zip = BudgetedZipIndex::new(
        Cursor::new(bytes),
        JarScanBudget::new(JarScanBudgetConfig::default()),
    )
    .unwrap();
    assert_eq!(
        zip.collect_top_level_packages(),
        ["a.b", "java2.custom", "net.minecraftx.mod"]
    );
}

#[test]
fn optional_server_only_language_loaders_and_quilt_or_unless_avoid_false_positives() {
    // 1. Fabric server-only mod must not trigger missing deps on desktop client;
    //    `fabric-api` satisfies legacy `fabric`, and hyphen/underscore IDs match.
    let dir = tempdir().unwrap();
    write(
        dir.path(),
        "server_only.jar",
        &fabric(
            json!({
                "id": "srv_tool",
                "version": "1.0.0",
                "environment": "server",
                "depends": {"missing_server_lib": "*"}
            }),
            &[],
        ),
    );
    write(
        dir.path(),
        "fabric_api.jar",
        &fabric(json!({"id": "fabric-api", "version": "0.115.0"}), &[]),
    );
    write(
        dir.path(),
        "cloth.jar",
        &fabric(json!({"id": "cloth-config", "version": "15.0.140"}), &[]),
    );
    write(
        dir.path(),
        "consumer.jar",
        &fabric(
            json!({
                "id": "consumer",
                "version": "1.0.0",
                "depends": {"fabric": "*", "cloth_config": ">=15.0.0"},
                "recommends": {"optional_missing": "*"},
                "suggests": {"another_optional": "*"}
            }),
            &[],
        ),
    );
    let report = inspect_instance(&request(dir.path(), LoaderKind::Fabric)).unwrap();
    assert!(
        report.anomalies.is_empty(),
        "unexpected anomalies: {:?}",
        report.anomalies
    );

    // 2. Forge/NeoForge built-in language loaders (javafml/mclanguage), `discouraged`,
    //    Forge ordering-only entries, and Sodium/Embeddium drop-in equivalence.
    let forge_dir = tempdir().unwrap();
    let addon = r#"
[[mods]]
modId = "shader_addon"
version = "1.0.0"
[[dependencies.shader_addon]]
modId = "javafml"
mandatory = true
versionRange = "[47,)"
[[dependencies.shader_addon]]
modId = "rubidium"
mandatory = true
versionRange = "[0.7,)"
[[dependencies.shader_addon]]
modId = "ordering_only_opt"
ordering = "AFTER"
[[dependencies.shader_addon]]
modId = "soft_discouraged"
type = "discouraged"
versionRange = "[1,)"
"#;
    let embeddium = "[[mods]]\nmodId = 'embeddium'\nversion = '0.3.31'\n";
    write(
        forge_dir.path(),
        "addon.jar",
        &jar([("META-INF/mods.toml", addon.as_bytes())]),
    );
    write(
        forge_dir.path(),
        "embeddium.jar",
        &jar([("META-INF/mods.toml", embeddium.as_bytes())]),
    );
    let forge_report = inspect_instance(&request(forge_dir.path(), LoaderKind::Forge)).unwrap();
    assert!(
        forge_report.anomalies.is_empty(),
        "embeddium + javafml + ordering-only should have 0 errors: {:?}",
        forge_report.anomalies
    );

    // Without embeddium, Forge `rubidium` dependency advertises selectable alternatives.
    fs::remove_file(forge_dir.path().join("embeddium.jar")).unwrap();
    let missing_forge = inspect_instance(&request(forge_dir.path(), LoaderKind::Forge)).unwrap();
    let Some(InspectionAnomaly::MissingDependency {
        target_mod_id,
        alternatives,
        ..
    }) = missing_forge.anomalies.first()
    else {
        panic!("expected MissingDependency: {:?}", missing_forge.anomalies);
    };
    assert_eq!(target_mod_id, "rubidium");
    assert!(alternatives.contains(&"embeddium".to_owned()));
    assert!(alternatives.contains(&"sodium".to_owned()));

    // 3. Quilt OR-arrays (`depends: [[a, b]]`) and `unless` conditional clauses.
    let quilt_dir = tempdir().unwrap();
    let quilt_mod = br#"{
        "quilt_loader": {
            "id": "quilt_consumer",
            "version": "1.0.0",
            "depends": [
                [{"id": "org.example:choice_a", "versions": ">=1.0"}, {"id": "choice_b", "versions": ">=2.0"}],
                {"id": "skipped_when_b_present", "unless": "choice_b"},
                [{"id": "either_opt_a"}, {"id": "either_opt_b", "optional": true}]
            ]
        }
    }"#;
    write(
        quilt_dir.path(),
        "quilt_consumer.jar",
        &jar([("quilt.mod.json", quilt_mod.as_slice())]),
    );
    // Neither choice_a nor choice_b installed -> reports choice_a with alternatives=["choice_b"],
    // skips optional OR group, and reports skipped_when_b_present.
    let quilt_missing = inspect_instance(&request(quilt_dir.path(), LoaderKind::Quilt)).unwrap();
    let choice_dep = quilt_missing.anomalies.iter().find(|a| {
        matches!(a, InspectionAnomaly::MissingDependency { target_mod_id, .. } if target_mod_id == "choice_a")
    });
    assert!(
        matches!(choice_dep, Some(InspectionAnomaly::MissingDependency { alternatives, .. }) if alternatives == &vec!["choice_b".to_owned()]),
        "expected OR-group alternatives: {:?}",
        quilt_missing.anomalies
    );
    assert!(!quilt_missing.anomalies.iter().any(|a| {
        matches!(a, InspectionAnomaly::MissingDependency { target_mod_id, .. } if target_mod_id == "either_opt_a")
    }));

    // Installing `choice_b` satisfies BOTH the OR-group AND the `unless` condition!
    write(
        quilt_dir.path(),
        "choice_b.jar",
        &fabric(json!({"id": "choice_b", "version": "2.4.0"}), &[]),
    );
    let quilt_satisfied = inspect_instance(&request(quilt_dir.path(), LoaderKind::Quilt)).unwrap();
    assert!(
        quilt_satisfied.anomalies.is_empty(),
        "installing choice_b must satisfy OR-group and unless clause: {:?}",
        quilt_satisfied.anomalies
    );
}

#[test]
fn quilt_versioned_unless_agrees_between_validation_and_provider_proof() {
    for (version, waived) in [("1.0", false), ("2.4", true), ("3.0", false)] {
        let dir = tempdir().unwrap();
        let manifest = br#"{"quilt_loader":{"id":"consumer","version":"1","depends":[{"id":"support","unless":{"id":"org.example:waiver","versions":{"all":[">=2","<3"]}}}]}}"#;
        write(
            dir.path(),
            "consumer.jar",
            &jar([("quilt.mod.json", manifest.as_slice())]),
        );
        write(
            dir.path(),
            "waiver.jar",
            &fabric(json!({"id":"waiver", "version":version}), &[]),
        );
        let report = inspect_instance(&request(dir.path(), LoaderKind::Quilt)).unwrap();
        assert_eq!(report.anomalies.is_empty(), waived);
        let graph = RequiredProviderGraph::new(LoaderKind::Quilt, &report);
        let edge = &graph.requirements()["mods/consumer.jar"][0];
        assert_eq!(
            edge.providers
                .iter()
                .any(|p| p.proof == ProviderProof::Unless),
            waived
        );
    }
}
