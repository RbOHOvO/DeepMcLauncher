//! Quilt 显式别名版本的补前置门禁回归。

use super::*;
use crate::types::ParsedModInfo;

#[test]
fn explicit_quilt_alias_version_never_falls_back_to_parent_version() {
    let mut jar = InspectedJar {
        classification: JarClassification::Parsed,
        loader: Some(LoaderKind::Quilt),
        mods: vec![ParsedModInfo {
            mod_id: "parent".into(),
            version: "2.0.0".into(),
            display_name: None,
            provides: vec!["foo".into()],
            dependencies: vec![],
        }],
        provided_versions: BTreeMap::from([("foo".into(), "1.0.0".into())]),
        ..Default::default()
    };
    let version = ModrinthVersion {
        id: "version".into(),
        project_id: "project".into(),
        version_number: "2.0.0".into(),
        date_published: "2025-02-01T00:00:00Z".into(),
        game_versions: vec!["1.21.1".into()],
        loaders: vec!["quilt".into()],
        files: vec![],
        source: "modrinth".into(),
        third_party_download_allowed: true,
        website_url: None,
    };
    let mut item = ResolvedMissingDep {
        mod_id: "foo".into(),
        required_range: VersionRange::parse_semver(">=2.0.0").unwrap(),
        candidate: CandidateVersionMatch {
            slug: "foo".into(),
            mod_ids: vec!["foo".into()],
            version,
        },
        file: ModrinthFile {
            filename: "parent.jar".into(),
            url: "https://cdn.modrinth.com/data/project/parent.jar".into(),
            primary: true,
            size: 1,
            hashes: BTreeMap::new(),
        },
    };
    assert!(!provides(&jar, &item));
    let mut nested = jar.clone();
    nested.mods[0].mod_id = "foo".into();
    jar.nested_mods.push(nested);
    assert!(provides(&jar, &item));
    item.mod_id = "parent".into();
    assert!(provides(&jar, &item));
}

#[test]
fn quilt_jar_with_malformed_provided_version_is_rejected_by_resolver() {
    use std::io::Write;
    use zip::write::SimpleFileOptions;

    let dir = tempfile::tempdir().unwrap();
    for (index, version) in ["123", "true", "[]", "{}", "null", "\"\"", "\"  \""]
        .into_iter()
        .enumerate()
    {
        let jar = std::fs::File::create(dir.path().join(format!("parent-{index}.jar"))).unwrap();
        let mut jar = zip::ZipWriter::new(jar);
        jar.start_file("quilt.mod.json", SimpleFileOptions::default())
            .unwrap();
        write!(jar, r#"{{"quilt_loader":{{"id":"parent","version":"2.0.0","provides":[{{"id":"foo","version":{version}}}]}}}}"#).unwrap();
        jar.finish().unwrap();
    }
    let report = inspect_instance(&InspectInstanceRequest {
        mods_dir: dir.path().to_owned(),
        loader: LoaderKind::Quilt,
        loader_version: "0.27.1".into(),
        mc_version: "1.21.1".into(),
        java_major: 21,
        budget: Default::default(),
    })
    .unwrap();
    let item = ResolvedMissingDep {
        mod_id: "foo".into(),
        required_range: VersionRange::parse_semver(">=2.0.0").unwrap(),
        candidate: CandidateVersionMatch {
            slug: "foo".into(),
            mod_ids: vec!["foo".into()],
            version: ModrinthVersion {
                id: "version".into(),
                project_id: "project".into(),
                version_number: "2.0.0".into(),
                date_published: String::new(),
                game_versions: vec!["1.21.1".into()],
                loaders: vec!["quilt".into()],
                files: vec![],
                source: "modrinth".into(),
                third_party_download_allowed: true,
                website_url: None,
            },
        },
        file: ModrinthFile {
            filename: "parent.jar".into(),
            url: "https://cdn.modrinth.com/data/project/parent.jar".into(),
            primary: true,
            size: 1,
            hashes: BTreeMap::new(),
        },
    };
    assert_eq!(report.outer_jars.len(), 7);
    for jar in &report.outer_jars {
        assert_eq!(jar.classification, JarClassification::Parsed);
        assert!(jar.mods[0].provides.is_empty());
        assert!(!provides(jar, &item));
    }
}

#[tokio::test]
async fn multi_choice_alternatives_never_auto_install_and_preserve_options() {
    let mut report = InspectionReport::default();
    report.anomalies.push(InspectionAnomaly::MissingDependency {
        target_mod_id: "rubidium".into(),
        is_virtual_env: false,
        required_by: vec![],
        required_ranges: vec!["[0.7,)".into()],
        intersected_range: VersionRange::parse_maven("[0.7,)").ok(),
        alternatives: vec!["embeddium".into(), "sodium".into()],
    });
    let client = ModrinthClient::with_base_url(reqwest::Client::new(), "http://127.0.0.1:1");
    let plan = plan_missing_deps_zero_ai(
        &report,
        LoaderKind::Forge,
        "1.20.1",
        &client,
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert!(plan.ready_to_install.is_empty());
    assert_eq!(plan.ambiguous_or_unverified.len(), 1);
    assert_eq!(plan.ambiguous_or_unverified[0].mod_id, "rubidium");
    assert_eq!(
        plan.ambiguous_or_unverified[0].alternatives,
        vec!["embeddium".to_owned(), "sodium".to_owned()]
    );
    assert!(plan.ambiguous_or_unverified[0].reason.contains("多种可选"));
}
