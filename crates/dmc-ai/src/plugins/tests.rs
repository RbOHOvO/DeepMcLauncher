//! 插件中心（MCP 客户端、凭据脱敏、Skills 导入导出与冻结工具表扩展）单测与集成测试。

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::post;
use axum::{Json, Router};
use dmc_core::storage::FsPaths;
use dmc_core::{AppCore, CallRequest};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

use super::{
    active_mcp_bindings, active_skills_for_scope, format_skill_md, parse_skill_md,
    probe_mcp_server, validate_mcp_http_url, McpBoundTool, McpTransport, SkillRecord,
};
use crate::desktop_bridge::DesktopBridge;
use crate::diary::SessionScope;
use crate::tools::FrozenTools;

fn test_core() -> (TempDir, Arc<AppCore>) {
    let tmp = TempDir::new().unwrap();
    let paths = FsPaths::from_roots(tmp.path().join("app"), tmp.path().join("data"));
    let core = Arc::new(AppCore::open(paths).unwrap());
    (tmp, core)
}

#[test]
fn skill_md_roundtrip_preserves_frontmatter_and_body() {
    let raw = r#"---
id: mc-crash-triage
name: 崩溃深度排错
description: 优先读取日志再做隔离副本验证
triggers: [崩溃, crash, Mixin]
---

# 排错步骤
1. 先用 `crash.analyze` 读取根因。
2. 创建隔离副本验证修复。
"#;
    let parsed = parse_skill_md(raw).unwrap();
    assert_eq!(parsed.id, "mc-crash-triage");
    assert_eq!(parsed.name, "崩溃深度排错");
    assert_eq!(parsed.description, "优先读取日志再做隔离副本验证");
    assert_eq!(parsed.triggers, vec!["崩溃", "crash", "Mixin"]);
    assert!(parsed.instructions.contains("crash.analyze"));

    let record = SkillRecord {
        id: parsed.id,
        name: parsed.name,
        description: parsed.description,
        enabled: true,
        scope: SessionScope::Global,
        triggers: parsed.triggers,
        instructions: parsed.instructions,
        updated_at: 0,
    };
    let rendered = format_skill_md(&record);
    let reparsed = parse_skill_md(&rendered).unwrap();
    assert_eq!(reparsed.id, record.id);
    assert_eq!(reparsed.name, record.name);
    assert_eq!(reparsed.triggers, record.triggers);
}

#[test]
fn mcp_http_url_rejects_embedded_credentials() {
    assert!(validate_mcp_http_url("https://user:pass@example.com/mcp").is_err());
    assert!(validate_mcp_http_url("file:///etc/passwd").is_err());
    assert!(validate_mcp_http_url("https://mcp.example.com/v1/mcp").is_ok());
}

#[test]
fn frozen_tools_with_mcp_is_deterministic_and_default_unchanged() {
    let base = FrozenTools::build_default();
    let empty_ext = FrozenTools::with_mcp_tools(&[]);
    assert_eq!(base.tools_json.as_ref(), empty_ext.tools_json.as_ref());

    let bindings = vec![
        McpBoundTool {
            server_id: "docs".to_owned(),
            server_name: "文档库".to_owned(),
            server_config_rev: 1,
            manifest_sha256: String::new(),
            server_read_only: true,
            orig_tool_name: "search_docs".to_owned(),
            description: "检索模组开发文档".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": { "query": { "type": "string" } },
                "required": ["query"]
            }),
            read_only: true,
        },
        McpBoundTool {
            server_id: "docs".to_owned(),
            server_name: "文档库".to_owned(),
            server_config_rev: 1,
            manifest_sha256: String::new(),
            server_read_only: false,
            orig_tool_name: "fetch_page".to_owned(),
            description: "读取页面内容".to_owned(),
            input_schema: json!({ "type": "object", "properties": {} }),
            read_only: false,
        },
    ];
    let first = FrozenTools::with_mcp_tools(&bindings);
    let second = FrozenTools::with_mcp_tools(&bindings);
    assert_eq!(first.tools_json.as_ref(), second.tools_json.as_ref());
    assert!(first.parameters("mcp__docs__search_docs").is_some());
    assert_eq!(
        first.command_for_tool("mcp__docs__search_docs"),
        "mcp.docs.search_docs"
    );
    assert!(first
        .mcp_binding("mcp.docs.search_docs")
        .is_some_and(|b| b.read_only));
    assert!(first
        .mcp_binding("mcp.docs.fetch_page")
        .is_some_and(|b| !b.read_only));
}

#[tokio::test]
async fn mcp_http_probe_secret_isolation_and_skills_scope_filtering() {
    async fn mock_mcp_handler(headers: HeaderMap, Json(body): Json<Value>) -> impl IntoResponse {
        let auth = headers
            .get("x-api-token")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if auth != "super-secret-mcp-token-9876" {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({"error": "missing token"})),
            )
                .into_response();
        }
        let id = body.get("id").cloned().unwrap_or(json!(1));
        match body.get("method").and_then(Value::as_str).unwrap_or("") {
            "initialize" => (
                StatusCode::OK,
                [("mcp-session-id", "sid-test-1")],
                Json(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "protocolVersion": "2025-03-26",
                        "serverInfo": { "name": "MockModDocs", "version": "1.0" },
                        "capabilities": { "tools": {} }
                    }
                })),
            )
                .into_response(),
            "notifications/initialized" => StatusCode::ACCEPTED.into_response(),
            "tools/list" => (
                StatusCode::OK,
                Json(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "tools": [{
                            "name": "lookup_mod",
                            "description": "查询模组百科",
                            "inputSchema": {
                                "type": "object",
                                "properties": { "slug": { "type": "string" } },
                                "required": ["slug"]
                            },
                            "annotations": { "readOnlyHint": true }
                        }]
                    }
                })),
            )
                .into_response(),
            "tools/call" => {
                let slug = body
                    .pointer("/params/arguments/slug")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                (
                    StatusCode::OK,
                    Json(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "content": [{ "type": "text", "text": format!("found:{slug}") }],
                            "isError": false
                        }
                    })),
                )
                    .into_response()
            }
            _ => StatusCode::BAD_REQUEST.into_response(),
        }
    }

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = Router::new().route("/mcp", post(mock_mcp_handler));
    let server_task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let (_tmp, core) = test_core();
    let bridge = DesktopBridge::new(Arc::clone(&core));
    let cancel = CancellationToken::new();

    // 1. 新增带加密请求头的 MCP 服务器，核实明文绝不落入 ai_plugins.json 或返回视图
    let upserted = bridge
        .invoke_desktop(
            CallRequest {
                command: "ai.mcp_upsert".to_owned(),
                params: json!({
                    "id": "mod-docs",
                    "name": "模组文档 MCP",
                    "description": "查询模组 API",
                    "enabled": true,
                    "transport": { "kind": "http", "url": format!("http://{addr}/mcp") },
                    "read_only": false,
                    "secret_entries": [{ "key": "x-api-token", "value": "super-secret-mcp-token-9876" }]
                }),
                confirm_token: None,
            },
            cancel.clone(),
        )
        .await
        .unwrap();
    let serialized_view = serde_json::to_string(&upserted).unwrap();
    assert!(!serialized_view.contains("super-secret-mcp-token-9876"));
    assert_eq!(upserted["has_secrets"], json!(true));
    assert_eq!(upserted["secret_keys"], json!(["x-api-token"]));

    let disk_json =
        std::fs::read_to_string(core.paths().unwrap().app_dir.join("ai_plugins.json")).unwrap();
    assert!(!disk_json.contains("super-secret-mcp-token-9876"));

    // 2. 探测并同步工具列表（未重传明文密钥，自动从加密箱解密）
    let tested = bridge
        .invoke_desktop(
            CallRequest {
                command: "ai.mcp_test".to_owned(),
                params: json!({ "id": "mod-docs" }),
                confirm_token: None,
            },
            cancel.clone(),
        )
        .await
        .unwrap();
    assert_eq!(tested["ok"], json!(true));
    assert_eq!(tested["tools"].as_array().unwrap().len(), 1);
    assert_eq!(tested["tools"][0]["name"], json!("lookup_mod"));
    assert_eq!(tested["tools"][0]["read_only"], json!(true));

    // 3. 核实运行期已绑定且可真实调用 MCP 工具
    let bindings = active_mcp_bindings(&core);
    assert_eq!(bindings.len(), 1);
    let call_out =
        super::execute_mcp_tool(&core, &bindings[0], &json!({ "slug": "sodium" }), &cancel)
            .await
            .unwrap();
    assert_eq!(call_out["ok"], json!(true));
    assert_eq!(call_out["text"], json!("found:sodium"));

    // 4. Skills 按作用域过滤与 SKILL.md 导入
    let skill = bridge
        .invoke_desktop(
            CallRequest {
                command: "ai.skill_upsert".to_owned(),
                params: json!({
                    "raw_skill_md": "---\nid: fps-tune\nname: 帧率调优\ntriggers: [卡顿, FPS]\n---\n先查 Sodium 与 Iris 配置。",
                    "enabled": true,
                    "scope": { "kind": "global" }
                }),
                confirm_token: None,
            },
            cancel.clone(),
        )
        .await
        .unwrap();
    assert_eq!(skill["id"], json!("fps-tune"));
    let active = active_skills_for_scope(&core, &SessionScope::Global, core.redactor()).unwrap();
    assert_eq!(active.as_array().unwrap().len(), 1);

    // 5. SSE 流响应探测也能直接解析
    let mut direct_secrets = BTreeMap::new();
    direct_secrets.insert(
        "x-api-token".to_owned(),
        "super-secret-mcp-token-9876".to_owned(),
    );
    let direct = probe_mcp_server(
        &core,
        &McpTransport::Http {
            url: format!("http://{addr}/mcp"),
            header_keys: vec!["x-api-token".to_owned()],
        },
        &direct_secrets,
        &cancel,
    )
    .await
    .unwrap();
    assert!(direct.ok);

    server_task.abort();
}

#[path = "tests_security.rs"]
mod tests_security;

mod credentials;

mod wave2;
