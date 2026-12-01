//! Runtime extraction path and exclusive file creation regressions.

use super::*;

#[test]
fn requires_nonempty_portable_members() {
    let root = Path::new("staging");
    assert_eq!(
        safe_join_relative(root, Path::new("./bin/java")).unwrap(),
        root.join("bin/java")
    );
    for relative in [
        "",
        ".",
        "C:foo",
        "lib/C:foo",
        "bin/java:stream",
        "con.txt",
        "lib/NUL",
        "lpt1.dll",
        "COM9",
        "prn",
        "AUX",
        "bad./file",
        "bin/name ",
        "../bin",
        "/bin",
    ] {
        assert_eq!(
            safe_join_relative(root, Path::new(relative))
                .unwrap_err()
                .code,
            crate::ErrorCode::SandboxViolation,
            "{relative:?}"
        );
    }
}

#[test]
fn duplicate_physical_archive_file_preserves_first_member() {
    let staging = tempfile::tempdir().unwrap();
    let write = |rel, mut bytes: &[u8]| {
        let target = safe_join_relative(staging.path(), Path::new(rel))?;
        write_regular_entry(&target, &mut bytes, None)
    };
    write("bin/java", b"first").unwrap();
    assert!(write("./bin/java", b"second").is_err());
    assert_eq!(
        std::fs::read(staging.path().join("bin/java")).unwrap(),
        b"first"
    );
}
