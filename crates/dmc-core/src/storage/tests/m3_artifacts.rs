//! 验证产物脱敏、可信会话分页、路径边界与保留策略。

use std::fs;
use std::time::{Duration, SystemTime};

use serde_json::json;
use tokio_util::sync::CancellationToken;

use super::*;
use crate::security::Redactor;
use crate::{AppCore, CallRequest, CommandDispatcher, DispatchChannel, ErrorCode};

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
    let age = |summary: &ArtifactSummary, seconds: u64| {
        let file = fs::OpenOptions::new()
            .write(true)
            .open(path(summary))
            .unwrap();
        file.set_modified(SystemTime::now() - Duration::from_secs(seconds))
            .unwrap();
        file
    };
    age(&expired, ARTIFACT_RETENTION_SECS as u64 + 10);
    age(&older, 10).set_len(ARTIFACT_MAX_TOTAL_BYTES).unwrap();
    assert_eq!(store.cleanup_expired_and_oversize(now).unwrap(), 2);
    assert!(!path(&expired).exists() && !path(&older).exists());
    assert!(path(&recent).exists());
}

#[tokio::test]
async fn dispatch_uses_trusted_session_and_never_decodes_session_from_params() {
    let temp = tempfile::tempdir().unwrap();
    let core = AppCore::open(FsPaths::from_roots(
        temp.path().join("app"),
        temp.path().join("data"),
    ))
    .unwrap();
    let summary = core
        .write_redacted_artifact("allowed", "result")
        .await
        .unwrap();
    let dispatcher = CommandDispatcher::new(core, DispatchChannel::LocalHttpApi);
    let mut req = CallRequest {
        command: "artifact.read".into(),
        params: json!({"artifact_id": summary.artifact_id}),
        confirm_token: None,
    };
    let token = CancellationToken::new();
    assert_eq!(
        dispatcher
            .dispatch(req.clone(), token.clone())
            .await
            .unwrap_err()
            .code,
        ErrorCode::SandboxViolation
    );
    assert_eq!(
        dispatcher
            .dispatch_for_session(req.clone(), token.clone(), "other")
            .await
            .unwrap_err()
            .code,
        ErrorCode::SandboxViolation
    );
    assert_eq!(
        dispatcher
            .dispatch_for_session(req.clone(), token.clone(), "allowed")
            .await
            .unwrap()["lines"][0],
        "result"
    );
    req.params["session_id"] = json!("allowed");
    assert_eq!(
        dispatcher
            .dispatch_for_session(req, token, "allowed")
            .await
            .unwrap_err()
            .code,
        ErrorCode::InvalidParams
    );
    let schemas = crate::commands::export_command_schemas(None).unwrap();
    assert_eq!(schemas["artifact.read"]["offline_supported"], false);
    assert!(schemas["artifact.read"]["params_schema"]["properties"]
        .get("session_id")
        .is_none());
    for command in [
        "jar.inspect",
        "workspace.write",
        "workspace.search",
        "mod.list",
        "mod.toggle",
        "mod.remove",
        "crash.analyze",
    ] {
        let schema = &schemas[command]["params_schema"];
        assert!(
            schema["properties"].get("clone_id").is_some(),
            "{command}: {schema}"
        );
        assert!(!schema["required"]
            .as_array()
            .unwrap()
            .contains(&json!("clone_id")));
    }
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

#[tokio::test]
async fn artifact_fork_copies_only_selected_owned_ids() {
    let temp = tempfile::tempdir().unwrap();
    let paths = FsPaths::from_roots(temp.path().join("app"), temp.path().join("data"));
    let core = AppCore::open(paths).unwrap();
    let selected = core
        .write_redacted_artifact("source", "selected")
        .await
        .unwrap()
        .artifact_id;
    let skipped = core
        .write_redacted_artifact("source", "unlisted")
        .await
        .unwrap()
        .artifact_id;
    let foreign = core
        .write_redacted_artifact("other", "foreign")
        .await
        .unwrap()
        .artifact_id;
    let ids = [selected.clone(), selected.clone(), foreign.clone()];
    assert_eq!(
        core.clone_artifacts_for_fork("source", "fork", &ids)
            .await
            .unwrap(),
        std::slice::from_ref(&selected)
    );
    let store = core.artifact_store().unwrap();
    assert_eq!(
        store
            .read_artifact_page("fork", &selected, 0, 10)
            .unwrap()
            .lines,
        ["selected"]
    );
    for id in [skipped, foreign] {
        assert_eq!(
            store
                .read_artifact_page("fork", &id, 0, 10)
                .unwrap_err()
                .code,
            ErrorCode::SandboxViolation
        );
    }
}

#[tokio::test]
async fn mutate_config_merges_updates_and_returns_its_committed_state() {
    let temp = tempfile::tempdir().unwrap();
    let paths = FsPaths::from_roots(temp.path().join("app"), temp.path().join("data"));
    let core = AppCore::open(paths.clone()).unwrap();
    let (mirror, network) = tokio::join!(
        core.mutate_config(|config| {
            config.mirrors.bmclapi.enabled = true;
            Ok(())
        }),
        core.mutate_config(|config| {
            config.network.max_concurrency = 3;
            Ok(())
        }),
    );
    assert!(mirror.unwrap().mirrors.bmclapi.enabled);
    assert_eq!(network.unwrap().network.max_concurrency, 3);
    let saved = ConfigStore::new(&paths.app_dir).load().unwrap();
    assert!(saved.mirrors.bmclapi.enabled);
    assert_eq!(saved.network.max_concurrency, 3);
}
