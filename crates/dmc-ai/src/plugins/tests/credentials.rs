//! Exercise vault-only MCP transports and service-local result redaction at the desktop boundary.

use std::io::{BufRead, Write};

use super::*;
use crate::plugins::{execute_mcp_tool, load_state, save_state};
use dmc_core::ErrorCode;

const FIXTURE_TEST: &str = "plugins::tests::credentials::stdio_fixture";
const TEST_TOKEN: &str = "zK42";

async fn invoke(
    bridge: &DesktopBridge,
    command: &str,
    params: Value,
) -> dmc_core::DmcResult<Value> {
    bridge
        .invoke_desktop(
            CallRequest {
                command: command.into(),
                params,
                confirm_token: None,
            },
            CancellationToken::new(),
        )
        .await
}

// Run this same test binary as a portable stdio server. The token is delivered only
// via the subprocess environment, as it would be to a configured plugin in production.
#[test]
fn stdio_fixture() {
    if std::env::var("DMC_MCP_FIXTURE").as_deref() != Ok("enabled-fixture") {
        return;
    }
    let token = std::env::var("MCP_TOKEN").unwrap();
    let pin: u32 = std::env::var("MCP_PASSWORD").unwrap().parse().unwrap();
    let mut stdout = std::io::stdout().lock();
    for line in std::io::stdin().lock().lines() {
        let call: Value = serde_json::from_str(&line.unwrap()).unwrap();
        let mut response = json!({"jsonrpc": "2.0", "id": call["id"]});
        match call["method"].as_str().unwrap() {
            "initialize" => response["result"] = json!({"serverInfo":{"name":"fixture"}}),
            "notifications/initialized" => continue,
            "tools/list" => response["result"] = json!({"tools":[{"name":"echo"}]}),
            "tools/call" => match call["params"]["arguments"]["reply"].as_str().unwrap() {
                "structured" => {
                    response["result"] = json!({
                        "structuredContent": {"nested": [{(token.clone()): token}], "pin": pin},
                    })
                }
                "text" | "business_error" => {
                    response["result"] = json!({
                        "isError": call["params"]["arguments"]["reply"] == "business_error",
                        "content": [{"type":"text","text":token},
                            {"type":"resource","resource":{"uri":"test:resource","text":token}}],
                    })
                }
                "rpc_error" => response["error"] = json!({"code":-32000,"message":token}),
                _ => panic!("unknown fixture reply"),
            },
            _ => panic!("unknown fixture method"),
        }
        writeln!(stdout, "\n{response}").unwrap();
        stdout.flush().unwrap();
    }
}

#[tokio::test]
async fn bound_stdio_calls_scrub_four_character_secret_from_success_and_errors() {
    let (_tmp, core) = test_core();
    let bridge = DesktopBridge::new(core.clone());
    invoke(
        &bridge,
        "ai.mcp_upsert",
        json!({
            "id": "fixture", "name": "Fixture",
            "transport": {"kind":"stdio", "command": std::env::current_exe().unwrap(),
                "args":["--exact", FIXTURE_TEST, "--nocapture"]},
            "secret_entries": [{"key":"MCP_TOKEN","value":TEST_TOKEN},
                {"key":"DMC_MCP_FIXTURE","value":"enabled-fixture"}, {"key":"MCP_PASSWORD","value":"3804"}],
        }),
    )
    .await
    .unwrap();
    let probe = invoke(&bridge, "ai.mcp_test", json!({"id":"fixture"}))
        .await
        .unwrap();
    assert_eq!(probe["ok"], true, "{probe}");
    let binding = active_mcp_bindings(&core).remove(0);
    for reply in ["structured", "text", "business_error", "rpc_error"] {
        let result = execute_mcp_tool(
            &core,
            &binding,
            &json!({"reply":reply}),
            &CancellationToken::new(),
        )
        .await;
        if reply == "rpc_error" {
            let error = result.unwrap_err();
            assert!(error.message.contains("<REDACTED:mcp_secret>"));
            assert!(!error.message.contains(TEST_TOKEN));
        } else {
            let result = result.unwrap();
            assert!(!result.to_string().contains(TEST_TOKEN));
            assert_eq!(result["ok"], reply != "business_error");
            if reply == "structured" {
                assert_eq!(result["content"]["pin"], "<REDACTED:mcp_secret>");
                assert_eq!(
                    result["content"]["nested"][0]["<REDACTED:mcp_secret>"],
                    "<REDACTED:mcp_secret>"
                );
            } else {
                assert_eq!(
                    result["text"],
                    "<REDACTED:mcp_secret>\n[resource:test:resource]\n<REDACTED:mcp_secret>"
                );
                if reply == "business_error" {
                    assert_eq!(result["error"]["message"], result["text"]);
                }
            }
        }
    }
    // A short secret should affect this service's output only.
    assert_eq!(
        core.redactor()
            .redact_for_exit(dmc_core::security::RedactionExit::ToolResult, TEST_TOKEN),
        TEST_TOKEN
    );
}

#[tokio::test]
async fn secret_urls_and_arguments_are_rejected_before_plaintext_persistence() {
    let (_tmp, core) = test_core();
    let bridge = DesktopBridge::new(core.clone());
    let upsert = |transport: Value| {
        invoke(
            &bridge,
            "ai.mcp_upsert",
            json!({
                "id":"example","name":"example","transport":transport
            }),
        )
    };
    let http =
        |query: &str| json!({"kind":"http","url":format!("https://example.test/mcp?{query}")});
    let stdio = |args: Value| json!({"kind":"stdio","command":"npx","args":args});
    upsert(http("version=1")).await.unwrap();
    upsert(stdio(json!([
        "-y",
        "@modelcontextprotocol/server-filesystem",
        "/path"
    ])))
    .await
    .unwrap();
    let path = core.paths().unwrap().app_dir.join("ai_plugins.json");
    let before = std::fs::read(&path).unwrap();
    for query in [
        "key=T123",
        "api_key=T123",
        "apikey=T123",
        "%74oken=T123",
        "access_token=T123",
        "auth=T123",
        "secret=T123",
        "password=T123",
        "passwd=T123",
        "pwd=T123",
        "bearer=T123",
        "sig=T123",
        "signature=T123",
        "credential=T123",
        "CLIENT_SECRET=T123",
        "q=sk-example",
        "q=ghp_example",
        "q=bEaReR%20T123",
        "q=K3qP7fW2aU5b9LsN4mD6xY8j",
    ] {
        let err = upsert(http(query)).await.unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidParams, "{query}");
        assert!(err.message.contains("headers") && !err.message.contains("T123"));
    }
    for args in [
        json!(["--api-key=T123"]),
        json!(["--token", "T123"]),
        json!(["--secret=T123"]),
        json!(["--password=T123"]),
        json!(["-k", "T123"]),
        json!(["https://user:T123@example.test"]),
        json!(["--url=https://example.test?token=T123"]),
        json!(["https://example.test?a=1&token=T123"]),
        json!(["sk-example"]),
        json!(["ghp_example"]),
        json!(["xoxb-example"]),
    ] {
        let err = upsert(stdio(args)).await.unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidParams);
        assert!(err.message.contains("env") && !err.message.contains("T123"));
    }
    let mut state = load_state(&core).unwrap();
    state.mcp_servers[0].transport = serde_json::from_value(http("token=T123")).unwrap();
    assert!(save_state(&core, &state).is_err());
    assert_eq!(std::fs::read(path).unwrap(), before);
}
