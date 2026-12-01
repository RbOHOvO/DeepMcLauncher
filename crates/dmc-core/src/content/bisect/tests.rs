//! Exercise trial planning with descriptors parsed from physical, nested Fabric/Quilt and Forge ZIPs.

use super::*;
use crate::content::inspector::{
    inspect_instance, InspectInstanceRequest, InspectionAnomaly, ProviderProof,
    RequiredProviderGraph,
};
use crate::types::LoaderKind;
use serde_json::{json, Value};
use std::{
    collections::BTreeSet,
    fs,
    io::{Cursor, Write},
    path::Path,
};
use zip::write::SimpleFileOptions;

fn jar(entries: &[(&str, Vec<u8>)]) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, bytes) in entries {
        writer
            .start_file(*name, SimpleFileOptions::default())
            .unwrap();
        writer.write_all(bytes).unwrap();
    }
    writer.finish().unwrap().into_inner()
}
fn fabric(dir: &Path, name: &str, value: Value) {
    fs::write(
        dir.join(format!("{name}.jar")),
        jar(&[("fabric.mod.json", value.to_string().into_bytes())]),
    )
    .unwrap();
}
fn graph(dir: &Path, loader: LoaderKind) -> RequiredProviderGraph {
    let report = inspect_instance(&InspectInstanceRequest {
        mods_dir: dir.into(),
        loader,
        mc_version: "1.21".into(),
        java_major: 21,
        loader_version: "5".into(),
        budget: Default::default(),
    })
    .unwrap();
    assert!(!report
        .anomalies
        .iter()
        .any(|a| matches!(a, InspectionAnomaly::OrderingCycle { .. })));
    RequiredProviderGraph::new(loader, &report)
}
fn paths(names: &[&str]) -> BTreeSet<String> {
    names
        .iter()
        .map(|name| format!("mods/{name}.jar"))
        .collect()
}

#[test]
fn nine_suspects_narrow_in_four_trials_and_keep_shared_nested_alias_provider() {
    let dir = tempfile::tempdir().unwrap();
    let nested = jar(&[("quilt.mod.json", br#"{"quilt_loader":{"id":"inner","version":"1","provides":[{"id":"shared_api","version":"2"}]}}"#.to_vec())]);
    let outer = jar(&[
        (
            "fabric.mod.json",
            br#"{"id":"lib","version":"1","jars":["lib.jar"]}"#.to_vec(),
        ),
        ("lib.jar", nested),
    ]);
    fs::write(dir.path().join("lib.jar"), outer).unwrap();
    for i in 0..9 {
        let id = format!("mod{i}");
        fabric(
            dir.path(),
            &id,
            json!({"id":id, "version":"1","depends":{"shared_api":">=2","java":">=17","minecraft":">=1.20","quilt_loader":">=1"}}),
        );
    }
    let graph = graph(dir.path(), LoaderKind::Quilt);
    let edge = graph.requirements()["mods/mod0.jar"]
        .iter()
        .find(|edge| edge.capability == "shared_api")
        .unwrap();
    assert_eq!(edge.providers[0].proof, ProviderProof::Alias);
    assert_eq!(
        edge.providers[0]
            .location
            .source
            .as_ref()
            .unwrap()
            .nested_entries,
        ["lib.jar"]
    );
    for culprit in 0..9 {
        let offender = format!("mods/mod{culprit}.jar");
        let mut planner = BisectPlanner::new(graph.clone(), &[], &[]).unwrap();
        let mut narrowing = 0;
        let mut trials = 0;
        while let Some(mask) = planner.next_trial() {
            assert!(mask.contains("mods/lib.jar") && graph.admits(&mask));
            narrowing += usize::from(planner.remaining_suspects().len() > 1);
            trials += 1;
            assert!(trials <= 6);
            let restored: BisectPlanner =
                serde_json::from_slice(&serde_json::to_vec(&planner).unwrap()).unwrap();
            assert_eq!(restored.next_trial(), Some(mask.clone()));
            planner.record(&mask, mask.contains(&offender));
        }
        assert!(narrowing <= 4);
        assert_eq!(planner.verdict(), Some(BisectVerdict::Confirmed));
        assert_eq!(planner.remaining_suspects(), [offender]);
    }
}

#[test]
fn versioned_quilt_alternatives_require_a_compatible_concrete_provider() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("request.jar"), jar(&[("quilt.mod.json", br#"{"quilt_loader":{"id":"request","version":"1","depends":[[{"id":"first","versions":">=7"},{"id":"alternative","versions":">=2"}]]}}"#.to_vec())])).unwrap();
    fabric(dir.path(), "first", json!({"id":"first","version":"1"}));
    fabric(
        dir.path(),
        "alternate",
        json!({"id":"alternate","version":"2","provides":["alternative"]}),
    );
    let valid = graph(dir.path(), LoaderKind::Quilt);
    assert_eq!(
        valid.closure(&paths(&["request"])).unwrap(),
        paths(&["request", "alternate"])
    );
    fabric(
        dir.path(),
        "alternate",
        json!({"id":"alternate","version":"1.0.0","provides":["alternative"]}),
    );
    let invalid = graph(dir.path(), LoaderKind::Quilt);
    assert!(invalid.closure(&paths(&["request"])).is_none());
    let planner = BisectPlanner::new(invalid, &[], &[]).unwrap();
    assert!(planner.next_trial().is_none());
    assert_eq!(planner.verdict(), Some(BisectVerdict::Unsplittable));
    assert_eq!(planner.estimated_remaining_trials(), None);
}

#[test]
fn mutually_required_forge_jars_toggle_together_and_heuristic_substitutes_do_not_authorize_trials()
{
    let dir = tempfile::tempdir().unwrap();
    for (id, dep) in [("a", "b"), ("b", "a")] {
        let toml = format!("[[mods]]\nmodId='{id}'\nversion='1'\n[[dependencies.{id}]]\nmodId='{dep}'\nmandatory=true\nversionRange='[1,2)'");
        fs::write(
            dir.path().join(format!("{id}.jar")),
            jar(&[("META-INF/mods.toml", toml.into_bytes())]),
        )
        .unwrap();
    }
    let graph1 = graph(dir.path(), LoaderKind::Forge);
    assert_eq!(graph1.closure(&paths(&["a"])), Some(paths(&["a", "b"])));
    let planner = BisectPlanner::new(graph1, &["mods/a.jar".into()], &[]).unwrap();
    assert_eq!(planner.remaining_suspects(), ["mods/a.jar", "mods/b.jar"]);
    let mask = planner.next_trial().unwrap();
    assert_eq!(mask.contains("mods/a.jar"), mask.contains("mods/b.jar"));

    fs::write(dir.path().join("shader.jar"), jar(&[("META-INF/mods.toml", b"[[mods]]\nmodId='shader'\nversion='1'\n[[dependencies.shader]]\nmodId='rubidium'\nmandatory=true\nversionRange='[0.7,)'".to_vec())])).unwrap();
    fs::write(
        dir.path().join("fork.jar"),
        jar(&[(
            "META-INF/mods.toml",
            b"[[mods]]\nmodId='embeddium'\nversion='0.3'".to_vec(),
        )]),
    )
    .unwrap();
    assert!(graph(dir.path(), LoaderKind::Forge)
        .closure(&paths(&["shader"]))
        .is_none());
}

#[test]
fn missing_dependency_and_conditional_conflict_regressions_reject_a_projected_mask() {
    let dir = tempfile::tempdir().unwrap();
    for id in ["waiver", "active", "support"] {
        fabric(dir.path(), id, json!({"id":id,"version":"1"}));
    }
    fs::write(dir.path().join("consumer.jar"), jar(&[("quilt.mod.json", br#"{"quilt_loader":{"id":"consumer","version":"1","depends":[{"id":"support","unless":"waiver"}],"breaks":[{"id":"active","unless":"waiver"}]}}"#.to_vec())])).unwrap();
    let graph = graph(dir.path(), LoaderKind::Quilt);
    assert!(
        !graph.admits(&paths(&["consumer"])),
        "introduces a missing dependency"
    );
    assert!(
        !graph.admits(&paths(&["consumer", "support", "active"])),
        "introduces a conditional conflict"
    );
    assert!(graph.admits(&paths(&["consumer", "waiver", "active"])));
    let enabled = graph.closure(&paths(&["consumer"])).unwrap();
    assert!(graph.admits(&enabled));
}

#[test]
fn contradictory_focused_trial_reports_interaction_and_refuses_invalid_paths() {
    let dir = tempfile::tempdir().unwrap();
    for id in ["a", "b"] {
        fabric(dir.path(), id, json!({"id":id,"version":"1"}));
    }
    let graph = graph(dir.path(), LoaderKind::Fabric);
    assert!(BisectPlanner::new(graph.clone(), &["../saves".into()], &[]).is_err());
    let mut planner = BisectPlanner::new(graph, &[], &[]).unwrap();
    // A control with neither JAR still reproducing contradicts A's apparent positive result.
    let trial = planner.next_trial().unwrap();
    planner.record(&trial, true);
    let control = planner.next_trial().unwrap();
    assert!(control.is_empty());
    planner.record(&control, true);
    assert_eq!(planner.verdict(), Some(BisectVerdict::InteractionOrFlaky));
    assert!(planner.next_trial().is_none());
}

fn chain_fixture() -> RequiredProviderGraph {
    let dir = tempfile::tempdir().unwrap();
    for i in 0..120 {
        let id = format!("mod{i:03}");
        let mut meta = json!({"id": id, "version": "1"});
        if i < 119 {
            meta["depends"] = json!({format!("mod{:03}", i + 1): ">=1"});
        }
        fabric(dir.path(), &id, meta);
    }
    graph(dir.path(), LoaderKind::Fabric)
}

#[test]
fn chain_trials_keep_the_exact_physical_suffix_and_historical_tie_break() {
    let graph = chain_fixture();
    let external = paths(&["outside_the_inventory"]);
    assert_eq!(graph.closure(&external), Some(external));
    let mut planner = BisectPlanner::new(graph, &[], &[]).unwrap();
    for width in [60, 30, 45, 38, 42, 44] {
        let mask = planner.next_trial().unwrap();
        let expected: BTreeSet<_> = (120 - width..120)
            .map(|i| format!("mods/mod{i:03}.jar"))
            .collect();
        assert_eq!(mask, expected);
        // Campaigns can resume between any two observations, including with no compiled index.
        planner = serde_json::from_slice(&serde_json::to_vec(&planner).unwrap()).unwrap();
        planner.record(&mask, mask.contains("mods/mod075.jar"));
    }
    assert_eq!(planner.remaining_suspects(), ["mods/mod075.jar"]);
    assert_eq!(planner.verdict(), Some(BisectVerdict::Confirmed));
}

/// Time the full campaign. Graph construction and disk I/O are outside each sample.
#[test]
#[ignore = "manual bisect performance fixture"]
fn benchmark_dependency_chain_campaign() {
    use std::{hint::black_box, time::Instant};

    let graph = chain_fixture();
    let mut samples = Vec::new();
    for _ in 0..8 {
        let input = graph.clone();
        let start = Instant::now();
        let mut planner = BisectPlanner::new(input, &[], &[]).unwrap();
        let mut trials = Vec::new();
        while let Some(mask) = planner.next_trial() {
            trials.push(mask.len());
            let reproduced = mask.contains("mods/mod075.jar");
            planner.record(black_box(&mask), reproduced);
        }
        let elapsed = start.elapsed();
        assert_eq!(planner.remaining_suspects(), ["mods/mod075.jar"]);
        assert_eq!(planner.verdict(), Some(BisectVerdict::Confirmed));
        eprintln!("chain: {elapsed:?} {trials:?}");
        samples.push(elapsed);
    }
    samples.remove(0);
    samples.sort();
    eprintln!("median campaign: {:?}", samples[3]);
}
