//! 验证产物脱敏、可信会话分页、路径边界与保留策略。

use std::fs;
use std::time::{Duration, SystemTime};

use super::*;
use crate::security::Redactor;
use crate::ErrorCode;

#[test]
fn redacts_disk_and_preview_then_streams_page_with_clamped_limit() {
    let temp = tempfile::tempdir().unwrap();
    let store = ArtifactStore::new(temp.path());
    let redactor = Redactor::default();
    let secret = "unit-test-token-123456789";
    redactor.register("TEST", secret);
    let content = format!(
        "private {secret}\r\n{}",
        (1..=600).map(|n| format!("line {n}\n")).collect::<String>()
    );
    let summary = store
        .write_redacted_artifact("session_1", &content, &redactor)
        .unwrap();
    let disk = fs::read_to_string(
        temp.path()
            .join("cache/artifacts/session_1")
            .join(format!("{}.txt", summary.artifact_id)),
    )
    .unwrap();
    assert!(!disk.contains(secret));
    assert!(disk.contains("<REDACTED:TEST>"));
    assert!(!summary.preview_lines[0].contains(secret));
    assert_eq!(summary.total_bytes, disk.len() as u64);
    assert_eq!(summary.total_lines, 601);
    let page = store
        .read_artifact_page("session_1", &summary.artifact_id, 99, 1000)
        .unwrap();
    assert_eq!(
        (page.limit_lines, page.total_lines, page.lines.len()),
        (500, 601, 500)
    );
    assert_eq!(page.lines[0], "line 99");
    assert!(page.has_more);
    let last = store
        .read_artifact_page("session_1", &summary.artifact_id, 600, 10)
        .unwrap();
    assert_eq!(last.lines, ["line 600"]);
    assert!(!last.has_more);
    let past = store
        .read_artifact_page("session_1", &summary.artifact_id, usize::MAX, 5)
        .unwrap();
    assert!(past.lines.is_empty() && !past.has_more);
}

#[test]
fn ids_are_single_components_and_another_session_cannot_read() {
    let temp = tempfile::tempdir().unwrap();
    let store = ArtifactStore::new(temp.path());
    let redactor = Redactor::default();
    let first = store
        .write_redacted_artifact("first", "line", &redactor)
        .unwrap();
    store
        .write_redacted_artifact("second", "", &redactor)
        .unwrap();
    for session in ["second", "..", "a..b", "first/..", "\\first", "CON"] {
        assert_eq!(
            store
                .read_artifact_page(session, &first.artifact_id, 0, 1)
                .unwrap_err()
                .code,
            ErrorCode::SandboxViolation
        );
    }
    for artifact in ["..", "../second/a", ".hidden", "a\\b", "a:b", "LPT1"] {
        assert_eq!(
            store
                .read_artifact_page("first", artifact, 0, 1)
                .unwrap_err()
                .code,
            ErrorCode::SandboxViolation
        );
    }
    assert_eq!(
        store
            .write_redacted_artifact("../outside", "line", &redactor)
            .unwrap_err()
            .code,
        ErrorCode::SandboxViolation
    );
}

#[cfg(unix)]
#[test]
fn refuses_symlinked_session_and_artifact() {
    use std::os::unix::fs::symlink;
    let temp = tempfile::tempdir().unwrap();
    let store = ArtifactStore::new(temp.path());
    let redactor = Redactor::default();
    let summary = store
        .write_redacted_artifact("original", "private", &redactor)
        .unwrap();
    let root = temp.path().join("cache/artifacts");
    symlink(root.join("original"), root.join("aliased")).unwrap();
    assert_eq!(
        store
            .write_redacted_artifact("aliased", "escape", &redactor)
            .unwrap_err()
            .code,
        ErrorCode::SandboxViolation
    );
    assert_eq!(
        store
            .read_artifact_page("aliased", &summary.artifact_id, 0, 1)
            .unwrap_err()
            .code,
        ErrorCode::SandboxViolation
    );
    store
        .write_redacted_artifact("other", "", &redactor)
        .unwrap();
    let name = format!("{}.txt", summary.artifact_id);
    symlink(
        root.join("original").join(&name),
        root.join("other").join(&name),
    )
    .unwrap();
    assert_eq!(
        store
            .read_artifact_page("other", &summary.artifact_id, 0, 1)
            .unwrap_err()
            .code,
        ErrorCode::SandboxViolation
    );
    fs::remove_file(root.join("other").join(&name)).unwrap();
    fs::hard_link(
        root.join("original").join(&name),
        root.join("other").join(&name),
    )
    .unwrap();
    assert_eq!(
        store
            .read_artifact_page("other", &summary.artifact_id, 0, 1)
            .unwrap_err()
            .code,
        ErrorCode::SandboxViolation
    );
}

#[test]
fn registered_multiline_secrets_and_case_aliases_cannot_leak() {
    let tmp = tempfile::tempdir().unwrap();
    let store = ArtifactStore::new(tmp.path());
    let redactor = Redactor::default();
    redactor.register("MULTILINE", "private-first\nprivate-second");
    let summary = store
        .write_redacted_artifact(
            "Session_A",
            "line one\nprivate-first\nprivate-second\nline last",
            &redactor,
        )
        .unwrap();
    let page = store
        .read_artifact_page("Session_A", &summary.artifact_id, 0, 10)
        .unwrap();
    assert_eq!(
        page.lines,
        ["line one", "<REDACTED:MULTILINE>", "line last"]
    );
    assert_eq!(
        store
            .read_artifact_page("session_a", &summary.artifact_id, 0, 10)
            .unwrap_err()
            .code,
        ErrorCode::SandboxViolation,
    );
}

#[test]
fn retention_deletes_expired_and_oldest_oversize_files() {
    let temp = tempfile::tempdir().unwrap();
    let store = ArtifactStore::new(temp.path());
    let redactor = Redactor::default();
    let expired = store
        .write_redacted_artifact("session", "expired", &redactor)
        .unwrap();
    let older = store
        .write_redacted_artifact("session", "older", &redactor)
        .unwrap();
    let recent = store
        .write_redacted_artifact("session", "recent", &redactor)
        .unwrap();
    let now = chrono::Utc::now().timestamp();
    let path = |summary: &ArtifactSummary| {
        temp.path()
            .join("cache/artifacts/session")
            .join(format!("{}.txt", summary.artifact_id))
    };
    let writable = |summary: &ArtifactSummary| {
        fs::OpenOptions::new()
            .write(true)
            .open(path(summary))
            .unwrap()
    };
    writable(&expired)
        .set_modified(SystemTime::now() - Duration::from_secs(ARTIFACT_RETENTION_SECS as u64 + 10))
        .unwrap();
    let file = writable(&older);
    file.set_len(ARTIFACT_MAX_TOTAL_BYTES).unwrap();
    file.set_modified(SystemTime::now() - Duration::from_secs(10))
        .unwrap();
    drop(file);
    assert_eq!(store.cleanup_expired_and_oversize(now).unwrap(), 2);
    assert!(!path(&expired).exists() && !path(&older).exists());
    assert!(path(&recent).exists());
}

#[test]
fn read_artifact_page_enforces_line_and_page_byte_budgets() {
    let temp = tempfile::tempdir().unwrap();
    let store = ArtifactStore::new(temp.path());
    let redactor = Redactor::default();

    // Multi-byte UTF-8 straddling the 4 KiB truncation boundary without any newline.
    let huge_single = "中".repeat(4000); // 12,000 bytes > 4 KiB
    let single_summary = store
        .write_redacted_artifact("budget_session", &huge_single, &redactor)
        .unwrap();
    let single_page = store
        .read_artifact_page("budget_session", &single_summary.artifact_id, 0, 500)
        .unwrap();
    assert_eq!(single_page.total_lines, 1);
    assert_eq!(single_page.lines.len(), 1);
    assert!(!single_page.has_more);
    assert!(single_page.lines[0].ends_with("...[truncated]"));
    assert!(single_page.lines[0].len() <= ARTIFACT_MAX_LINE_BYTES + "...[truncated]".len());

    // 20 lines × 4,000 bytes = 80 KiB > 32 KiB single-page byte budget.
    let many_large: String = (0..20)
        .map(|idx| format!("{idx:02}:{}\n", "x".repeat(3997)))
        .collect();
    let multi_summary = store
        .write_redacted_artifact("budget_session", &many_large, &redactor)
        .unwrap();
    let mut offset = 0;
    let mut collected = Vec::new();
    loop {
        let page = store
            .read_artifact_page("budget_session", &multi_summary.artifact_id, offset, 500)
            .unwrap();
        assert_eq!(page.total_lines, 20);
        let bytes: usize = page.lines.iter().map(String::len).sum();
        assert!(bytes <= ARTIFACT_MAX_PAGE_BYTES);
        assert!(!page.lines.is_empty());
        offset += page.lines.len();
        collected.extend(page.lines);
        if !page.has_more {
            break;
        }
    }
    assert_eq!(collected.len(), 20);
    assert!(collected[0].starts_with("00:"));
    assert!(collected[19].starts_with("19:"));
}

#[test]
fn delete_session_artifacts_verifies_owner_and_removes_only_matching_session() {
    let temp = tempfile::tempdir().unwrap();
    let store = ArtifactStore::new(temp.path());
    let redactor = Redactor::default();

    assert!(!store.delete_session_artifacts("missing_sess").unwrap());

    let s1 = store
        .write_redacted_artifact("sess_alpha", "alpha content", &redactor)
        .unwrap();
    let s2 = store
        .write_redacted_artifact("sess_beta", "beta content", &redactor)
        .unwrap();
    assert!(store.delete_session_artifacts("sess_alpha").unwrap());
    assert!(!store.delete_session_artifacts("sess_alpha").unwrap());
    assert!(store
        .read_artifact_page("sess_alpha", &s1.artifact_id, 0, 10)
        .is_err());
    assert_eq!(
        store
            .read_artifact_page("sess_beta", &s2.artifact_id, 0, 10)
            .unwrap()
            .lines,
        ["beta content"]
    );

    // Tampered `.session-id` must be rejected without deleting files.
    fs::write(
        temp.path().join("cache/artifacts/sess_beta/.session-id"),
        b"other_owner",
    )
    .unwrap();
    assert_eq!(
        store
            .delete_session_artifacts("sess_beta")
            .unwrap_err()
            .code,
        ErrorCode::SandboxViolation
    );
    assert!(temp
        .path()
        .join("cache/artifacts/sess_beta")
        .join(format!("{}.txt", s2.artifact_id))
        .exists());
}

#[test]
fn read_artifact_page_filtered_matches_case_insensitive_with_line_numbers() {
    let temp = tempfile::tempdir().unwrap();
    let store = ArtifactStore::new(temp.path());
    let redactor = Redactor::default();
    let body = "alpha\nCreate-1.20.1-6.0.4.jar\nquark.jar\ncreatebetterfps-1.1.3.jar\nomega";
    let summary = store
        .write_redacted_artifact("sess_q", body, &redactor)
        .unwrap();

    let first = store
        .read_artifact_page_filtered("sess_q", &summary.artifact_id, 0, 1, Some("CREATE"))
        .unwrap();
    assert_eq!(first.total_lines, 2);
    assert!(first.has_more);
    assert_eq!(first.lines, ["L1: Create-1.20.1-6.0.4.jar"]);

    let second = store
        .read_artifact_page_filtered("sess_q", &summary.artifact_id, 1, 5, Some("create"))
        .unwrap();
    assert_eq!(second.total_lines, 2);
    assert!(!second.has_more);
    assert_eq!(second.lines, ["L3: createbetterfps-1.1.3.jar"]);

    let empty = store
        .read_artifact_page_filtered("sess_q", &summary.artifact_id, 0, 10, Some("no-such-mod"))
        .unwrap();
    assert_eq!(empty.total_lines, 0);
    assert!(!empty.has_more);
    assert!(empty.lines.is_empty());
}

#[path = "m3_artifacts_app.rs"]
mod app_tests;
