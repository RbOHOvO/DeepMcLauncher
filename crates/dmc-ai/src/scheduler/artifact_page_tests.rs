//! Reassemble legacy and newly redacted lines through the model's unchanged line-only request.

use super::*;
use dmc_core::storage::FsPaths;

#[tokio::test]
async fn artifact_suffix_and_original_line_boundaries_survive_paged_reads() {
    let temp = tempfile::tempdir().unwrap();
    let core = AppCore::open(FsPaths::from_roots(
        temp.path().join("app"),
        temp.path().join("data"),
    ))
    .unwrap();
    let large = format!("{}end of a retained line", "\u{1}🧭证据\\\"".repeat(5300));
    let body = format!("first\n{large}\n{}", "key-to-mask".repeat(320));
    // Existing artifacts use core's original on-disk format. Early and late secrets are
    // redacted before splitting, including a match that would straddle a fragment.
    let stored = core
        .artifact_store()
        .unwrap()
        .write_redacted_artifact("session", &body, core.redactor())
        .unwrap();
    core.redactor().register("late", "key-to-mask");
    let expected = core
        .redactor()
        .redact_for_exit(RedactionExit::ToolResult, &body);
    let mut offset = 0;
    let mut rebuilt = std::collections::BTreeMap::<u64, String>::new();
    loop {
        let page = read(
            &core,
            "session",
            &json!({"artifact_id":stored.artifact_id,"offset_line":offset,"limit_lines":7}),
        )
        .await
        .unwrap();
        assert!(json_bytes(&page).unwrap() <= 2048);
        for (value, position) in page["lines"]
            .as_array()
            .unwrap()
            .iter()
            .zip(page["line_positions"].as_array().unwrap())
        {
            let text = rebuilt.entry(position[0].as_u64().unwrap()).or_default();
            assert_eq!(position[1], text.chars().count());
            text.push_str(value.as_str().unwrap());
        }
        let Some(next) = page["next_offset_line"].as_u64() else {
            break;
        };
        assert!(next > offset);
        offset = next;
    }
    assert_eq!(
        rebuilt.into_values().collect::<Vec<_>>().join("\n"),
        expected
    );
    let forbidden = read(
        &core,
        "stranger",
        &json!({"artifact_id":stored.artifact_id,"offset_line":0,"limit_lines":1}),
    )
    .await
    .unwrap_err();
    assert_eq!(forbidden.code, dmc_core::ErrorCode::SandboxViolation);
}

#[tokio::test]
async fn filtered_fragment_cursor_advances_and_preserves_real_source_lines() {
    let temp = tempfile::tempdir().unwrap();
    let core = AppCore::open(FsPaths::from_roots(
        temp.path().join("app"),
        temp.path().join("data"),
    ))
    .unwrap();
    let body = format!("no match\n{}mixedCASE\nnone\nMixedCase", "a".repeat(5200));
    let stored = core
        .artifact_store()
        .unwrap()
        .write_redacted_artifact("s", &body, core.redactor())
        .unwrap();
    let args = |n| json!({"artifact_id":stored.artifact_id,"offset_line":n,"limit_lines":1,"query":"mixedcase"});
    let first = read(&core, "s", &args(0)).await.unwrap();
    assert!(first["lines"][0].as_str().unwrap().starts_with("L1: "));
    assert_eq!(first["line_positions"][0], json!([1, 0]));
    assert_eq!(first["next_offset_line"], 1);
    let last = read(
        &core,
        "s",
        &args(first["total_lines"].as_u64().unwrap() - 1),
    )
    .await
    .unwrap();
    assert_eq!(last["lines"][0], "L3: MixedCase");
    assert!(last["next_offset_line"].is_null());
}
