//! 验证大工具清单与旧封面都可恢复，且分叉重试不会重新授权。

use std::fs;

use dmc_core::security::Redactor;
use dmc_core::storage::FsPaths;
use serde_json::json;

use super::{DiaryEvent, SessionDiary, SessionScope};
use crate::diary_resume::{fork_session_with_tools, read_session_meta};
use crate::plugins::{McpBoundTool, McpToolSnapshot};

#[test]
fn legacy_cover_roundtrips_without_a_tool_field() {
    let legacy = json!({
        "type": "session_meta", "scope": {"kind": "global"},
        "session_id": "legacy", "forked_from": null, "created_at": 1
    });
    let event: DiaryEvent = serde_json::from_value(legacy.clone()).unwrap();
    assert!(matches!(
        event,
        DiaryEvent::SessionMeta {
            mcp_tools: None,
            ..
        }
    ));
    assert_eq!(serde_json::to_value(event).unwrap(), legacy);
}

#[test]
fn large_tool_cover_survives_fork_at_zero_and_retry_reuses_child_cover() {
    let dir = tempfile::tempdir().unwrap();
    let paths = FsPaths::from_roots(dir.path().join("app"), dir.path().join("data"));
    paths.ensure_app_dirs().unwrap();
    paths.ensure_data_dirs().unwrap();
    let redactor = Redactor::with_home("");
    let secret = "diary-cover-secret-fixture";
    redactor.register("api_key", secret);
    // 工具的合法枚举参数可能很大，封面不能再套用旧的 64 KiB 读取上限。
    let large = McpToolSnapshot {
        builtin_catalog_version: crate::tools::BuiltinCatalogVersion::V2,
        bindings: vec![McpBoundTool {
            manifest_sha256: "a".repeat(64),
            server_id: "wiki".into(),
            server_name: "Wiki".into(),
            server_config_rev: 1,
            server_read_only: true,
            orig_tool_name: "search".into(),
            description: secret.into(),
            input_schema: json!({"type":"string", "enum": ["m".repeat(70 * 1024)]}),
            read_only: true,
        }],
    };
    let parent = SessionDiary::create_with_tools(
        &paths,
        "parent",
        SessionScope::Global,
        &redactor,
        McpToolSnapshot::default(),
    )
    .unwrap();
    let child = fork_session_with_tools(parent.path(), 0, "child", &paths, &redactor, || Ok(large))
        .unwrap();
    let cover = read_session_meta(child.path()).unwrap();
    assert!(
        matches!(cover, DiaryEvent::SessionMeta { mcp_tools: Some(ref s), .. } if s.bindings.len() == 1 && s.builtin_catalog_version == crate::tools::BuiltinCatalogVersion::V1)
    );
    let bytes = fs::read_to_string(child.path()).unwrap();
    assert!(bytes.len() > 64 * 1024);
    assert!(!bytes.contains(secret));
    assert!(bytes.contains("<REDACTED:"));
    drop(child);
    let retry = fork_session_with_tools(parent.path(), 0, "child", &paths, &redactor, || {
        panic!("重试不得再次冻结授权")
    })
    .unwrap();
    assert_eq!(read_session_meta(retry.path()).unwrap(), cover);
    assert_eq!(fs::read_to_string(retry.path()).unwrap(), bytes);
}

#[test]
fn mcp_cover_without_builtin_revision_decodes_as_v1() {
    let snapshot: McpToolSnapshot = serde_json::from_value(json!({"bindings":[]})).unwrap();
    assert_eq!(
        snapshot.builtin_catalog_version,
        crate::tools::BuiltinCatalogVersion::V1
    );
}
