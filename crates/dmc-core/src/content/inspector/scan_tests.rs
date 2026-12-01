//! Archive structure, budget boundaries and evidence classification on real ZIP bytes.

use super::*;
use std::fs;
use std::io::{Cursor, Write};
use zip::write::SimpleFileOptions;

fn zip(entries: impl IntoIterator<Item = (String, Vec<u8>)>) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, data) in entries {
        writer
            .start_file(
                name,
                SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored),
            )
            .unwrap();
        writer.write_all(&data).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

#[test]
fn hard_entry_limit_is_inclusive_across_a_nested_tree() {
    assert_eq!(MAX_TREE_ENTRIES, 4096);
    let dir = tempfile::tempdir().unwrap();
    for (n, name) in [(4094, "boundary.jar"), (4095, "above.jar")] {
        let child = zip((0..n).map(|i| (i.to_string(), Vec::new())));
        let outer = zip([
            (
                "fabric.mod.json".into(),
                br#"{"id":"test","version":"1","jars":["child.jar"]}"#.to_vec(),
            ),
            ("child.jar".into(), child),
        ]);
        fs::write(dir.path().join(name), outer).unwrap();
    }
    let cache = InspectorCache::default();
    let config = JarScanBudgetConfig {
        max_entries: usize::MAX,
        ..Default::default()
    };
    let scan =
        |name: &str| cache.scan_cached(LoaderKind::Fabric, config, name, &dir.path().join(name));
    assert_eq!(
        scan("boundary.jar").classification,
        JarClassification::Parsed
    );
    let above = scan("above.jar");
    assert_eq!(
        above.integrity_issue,
        Some(JarIntegrityIssue::BudgetExceeded)
    );
    assert!(!above.error.unwrap().contains("重新下载"));
}

#[test]
fn malformed_descriptor_zero_byte_and_broken_local_span_are_distinct() {
    let dir = tempfile::tempdir().unwrap();
    let mut broken = zip([("an_unopened_resource".into(), vec![1])]);
    let central = broken.windows(4).position(|p| p == b"PK\x01\x02").unwrap();
    broken[central + 20..central + 24].copy_from_slice(&1000u32.to_le_bytes());
    let cache = InspectorCache::default();
    for (i, (data, issue)) in [
        (Vec::new(), JarIntegrityIssue::ZeroByte),
        (vec![0x50, 0x4b], JarIntegrityIssue::InvalidZip),
        (broken, JarIntegrityIssue::InvalidZip),
        (
            zip([("fabric.mod.json".into(), b"not json".to_vec())]),
            JarIntegrityIssue::MalformedDescriptor,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let name = format!("{i}.jar");
        let path = dir.path().join(&name);
        fs::write(&path, data).unwrap();
        let jar = cache.scan_cached(LoaderKind::Fabric, Default::default(), &name, &path);
        assert_eq!(jar.integrity_issue, Some(issue), "{:?}", jar.error);
    }
}

#[test]
fn duplicate_central_names_report_invalid_zip_before_descriptor_selection() {
    let mut bytes = zip([
        (
            "fabric.mod.json".into(),
            br#"{"id":"one","version":"1"}"#.to_vec(),
        ),
        (
            "fabric.MOD.json".into(),
            br#"{"id":"two","version":"2"}"#.to_vec(),
        ),
    ]);
    let pos = bytes
        .windows(15)
        .rposition(|name| name == b"fabric.MOD.json")
        .unwrap();
    bytes[pos..pos + 15].copy_from_slice(b"fabric.mod.json");
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("duplicate.jar");
    fs::write(&path, bytes).unwrap();
    let jar = InspectorCache::default().scan_cached(
        LoaderKind::Fabric,
        Default::default(),
        "duplicate.jar",
        &path,
    );
    assert_eq!(jar.integrity_issue, Some(JarIntegrityIssue::InvalidZip));
    assert!(jar.error.unwrap().contains("重复"));
}
