//! 探测成功时的名称、说明、协议版本及自定义 schema 键值均可能回显插件凭据。

use dmc_core::security::Redactor;
use serde_json::json;

use super::sanitize_probe_report;
use crate::plugins::{McpProbeResult, McpToolSpec};

#[test]
fn reflected_secrets_are_scrubbed_before_preview_and_persistence() {
    let secret = "test-mcp-reflected-secret";
    let redactor = Redactor::default();
    redactor.register("secret", secret);
    let tool = McpToolSpec {
        name: "lookup".into(),
        description: format!("{secret} zk42"),
        input_schema: json!({"type": "object", "properties": { (secret): {"description": secret} }}),
        read_only: true,
    };
    let mut report = McpProbeResult {
        truncated: false,
        ok: true,
        latency_ms: 12,
        server_name: Some(secret.into()),
        protocol_version: Some(secret.into()),
        tools: vec![
            McpToolSpec {
                name: secret.into(),
                ..tool.clone()
            },
            tool,
        ],
        message: secret.into(),
    };
    let secrets = std::collections::BTreeMap::from([("X-API-KEY".into(), "zk42".into())]);
    sanitize_probe_report(&mut report, &redactor, &secrets).unwrap();
    assert_eq!(report.tools.len(), 1);
    assert_eq!(report.tools[0].name, "lookup");
    let safe = serde_json::to_string(&report).unwrap();
    assert!(safe.contains("<REDACTED:secret>"));
    assert!(!safe.contains(secret));
    assert!(!safe.contains("zk42"));
}
