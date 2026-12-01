//! 验证冷启动后的脱敏与实时清单身份，覆盖同源 HTTP 路径变化且修订号未变的情况。

use std::collections::BTreeMap;

use dmc_core::storage::FsPaths;
use dmc_core::AppCore;
use serde_json::json;

use super::freeze_mcp_snapshot;
use crate::plugins::{
    check_live_mcp_binding, save_state, McpTransport, PluginsFileState, MCP_REVOKED_MESSAGE,
};

#[tokio::test]
async fn cold_snapshot_masks_old_echoed_credentials_and_binds_full_endpoint() {
    let dir = tempfile::tempdir().unwrap();
    let paths = FsPaths::from_roots(dir.path().join("app"), dir.path().join("data"));
    let core = AppCore::open(paths.clone()).unwrap();
    let echoed = "opaque-fixture-custom-header";
    let secrets = BTreeMap::from([
        ("X-Custom".to_owned(), echoed.to_owned()),
        ("X-Pin".into(), "zk42".into()),
    ]);
    core.vault()
        .unwrap()
        .set(
            "mcp_secret:docs",
            dmc_core::RedactedSecret::new(serde_json::to_string(&secrets).unwrap()),
        )
        .unwrap();
    let mut state: PluginsFileState = serde_json::from_value(json!({
        "mcp_servers": [{
            "id": "docs", "name":"docs", "read_only":true,
            "transport": {"kind":"http","url":"https://example.org/first","header_keys":["X-Custom","X-Pin"]},
            "discovered_tools": [{
                "name":"lookup", "description":format!("{echoed} zk42"), "read_only":true,
                "input_schema":{"type":"object","properties":{(echoed):{"type":"string","default":echoed}}}
            }]
        }]
    })).unwrap();
    save_state(&core, &state).unwrap();
    drop(core);

    let core = AppCore::open(paths).unwrap();
    let frozen = freeze_mcp_snapshot(&core).unwrap();
    let serialized = serde_json::to_string(&frozen).unwrap();
    assert!(!serialized.contains(echoed));
    assert!(!serialized.contains("zk42"));
    assert!(!serialized.contains("example.org"));
    assert!(serialized.contains("<REDACTED:"));
    let binding = &frozen.bindings[0];
    check_live_mcp_binding(&core, binding).await.unwrap();

    let McpTransport::Http { url, .. } = &mut state.mcp_servers[0].transport else {
        unreachable!()
    };
    *url = "https://example.org/second".into();
    save_state(&core, &state).unwrap();
    let error = check_live_mcp_binding(&core, binding).await.unwrap_err();
    assert_eq!(error.message, MCP_REVOKED_MESSAGE);
}
