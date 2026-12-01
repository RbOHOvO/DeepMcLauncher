//! Model byte budgets after redaction and cursor arithmetic for filtered evidence pages.

use super::*;

#[test]
fn short_secrets_expanding_after_projection_preserve_counts_and_artifact() {
    let redactor = dmc_core::security::Redactor::with_home("");
    redactor.register("private", "x");
    let mut summary = json!({
        "status":"OK", "target":{"instance_id":"x".repeat(250)},
        "finding_count":80, "artifact_id":"art_1",
        "findings":(0..80).map(|_| json!({"code":"x".repeat(26),"severity":"error","count":5})).collect::<Vec<_>>()
    });
    redact_value(&redactor, RedactionExit::ToolResult, &mut summary).unwrap();
    assert!(size(&summary) > INLINE_BYTES);
    bound_summary(&mut summary);
    assert!(size(&summary) <= INLINE_BYTES);
    assert_eq!(summary["artifact_id"], "art_1");
    assert_eq!(summary["finding_count"], 80);
    assert!(!summary["findings"].as_array().unwrap().is_empty());
}

#[test]
fn externalization_matches_compact_json_at_the_exact_byte_boundary() {
    use dmc_core::storage::ARTIFACT_EXTERNALIZE_THRESHOLD_BYTES as LIMIT;
    let escaped: String = (0..=31).map(char::from).chain("\\\"数据".chars()).collect();
    let mut value = json!({
        escaped.clone(): [escaped, null, false, true, 0, -42, u64::MAX, 1.75e-100, [], {}],
        "padding": "",
    });
    let fixed = serde_json::to_vec(&value).unwrap().len();
    for bytes in [LIMIT - 1, LIMIT, LIMIT + 1] {
        value["padding"] = json!("p".repeat(bytes - fixed));
        assert_eq!(serde_json::to_vec(&value).unwrap().len(), bytes);
        assert_eq!(evidence_io::fits(&value, LIMIT), bytes <= LIMIT);
    }
}
