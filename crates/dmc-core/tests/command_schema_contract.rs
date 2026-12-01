//! Keep the desktop command snapshot in sync with the Rust registry.

use std::{env, fs, path::Path};

#[test]
fn desktop_snapshot_matches_registry() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../apps/desktop/src/api/generated/core-command-schemas.json");
    let schemas = dmc_core::commands::export_command_schemas(None).expect("export command schemas");
    let entries = schemas
        .into_iter()
        .map(|(key, value)| format!("  {}: {}", serde_json::to_string(&key).unwrap(), value))
        .collect::<Vec<_>>();
    let expected = format!("{{\n{}\n}}\n", entries.join(",\n"));
    assert!(expected.lines().count() <= 400);
    if env::var("UPDATE_SCHEMAS").as_deref() == Ok("1") {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, &expected).expect("write command snapshot");
    }
    // Git may check out the committed LF file as CRLF on Windows.
    let snapshot = fs::read_to_string(&path);
    assert!(
        snapshot.is_ok_and(|s| s.replace("\r\n", "\n") == expected),
        "{} is missing or stale. Run UPDATE_SCHEMAS=1 cargo test -p dmc-core --test command_schema_contract",
        path.display()
    );
}
