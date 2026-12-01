//! 通过真实调度队列验证撤权、身份漂移和审批等待期间的撤权均早停且不会创建进程。

use std::path::Path;
use std::sync::Arc;

use dmc_core::storage::FsPaths;
use dmc_core::{AppCore, CallRequest, DmcResult};
use serde_json::json;
use tokio_util::sync::CancellationToken;

use crate::cards::{FeedbackChannel, FeedbackReply, FeedbackRequest};
use crate::diary::{DiaryEvent, FeedbackDecision, SessionScope, ToolResultStatus};
use crate::llm_sse::StreamToolCall;
use crate::plugins::{
    active_mcp_bindings, load_state, save_state, McpServerRecord, McpTransport, PluginsFileState,
    MCP_REVOKED_MESSAGE,
};
use crate::scheduler::{ToolBatch, ToolBatchScheduler};
use crate::undo::TurnUndoTracker;
use crate::AiWorkbench;

fn local_server(marker: &Path, read_only: bool) -> McpServerRecord {
    // Unix 子进程若被错误派发会在握手前留下文件。其他平台以缺失可执行程序区分撤权与启动失败。
    let command = if cfg!(unix) {
        "/bin/sh"
    } else {
        "dmc-missing-test-executable"
    };
    serde_json::from_value(json!({
        "id": "local",
        "name": "local",
        "read_only": read_only,
        "transport": {
            "kind": "stdio", "command": command,
            "args": ["-c", "echo launched > \"$1\"", "local-mcp", marker],
        },
        "config_rev": 2, "tools_synced_rev": 2,
        "discovered_tools": [{ "name": "lookup", "read_only": read_only }],
    }))
    .unwrap()
}

struct DisableDuringApproval(Arc<AppCore>);

#[async_trait::async_trait]
impl FeedbackChannel for DisableDuringApproval {
    async fn request_feedback(
        &self,
        _: FeedbackRequest,
        _: CancellationToken,
    ) -> DmcResult<FeedbackReply> {
        let mut state = load_state(&self.0)?;
        state.mcp_servers[0].enabled = false;
        save_state(&self.0, &state)?;
        Ok(FeedbackReply::new(FeedbackDecision::Approved))
    }
}

enum Revocation {
    Disabled,
    Reenabled,
    Deleted,
    ArgumentsChanged,
    CommandChanged,
    WhileAwaitingApproval,
}

#[tokio::test]
async fn frozen_mcp_calls_stop_on_first_revocation_without_spawning() {
    for (index, revocation) in [
        Revocation::Disabled,
        Revocation::Reenabled,
        Revocation::Deleted,
        Revocation::ArgumentsChanged,
        Revocation::CommandChanged,
        Revocation::WhileAwaitingApproval,
    ]
    .into_iter()
    .enumerate()
    {
        let temp = tempfile::tempdir().unwrap();
        let paths = FsPaths::from_roots(temp.path().join("app"), temp.path().join("data"));
        let core = Arc::new(AppCore::open(paths).unwrap());
        let marker = temp.path().join("process-started");
        let record = local_server(
            &marker,
            !matches!(revocation, Revocation::WhileAwaitingApproval),
        );
        let mut state = PluginsFileState {
            mcp_servers: vec![record],
            ..Default::default()
        };
        save_state(&core, &state).unwrap();
        let id = format!("session_revoked_{index}");
        let scope = SessionScope::Global;
        let wb = AiWorkbench::new(Arc::clone(&core));
        let first = wb.open_or_create_session(&scope, &id).unwrap();
        let original = wb.freeze_prompt_readonly(&scope, &first.events).unwrap();
        drop(first);
        match revocation {
            Revocation::Reenabled => {
                let desktop = crate::desktop_bridge::DesktopBridge::new(Arc::clone(&core));
                for enabled in [false, true] {
                    desktop
                        .invoke_desktop(
                            CallRequest {
                                command: "ai.mcp_toggle".into(),
                                params: json!({"id": "local", "enabled": enabled}),
                                confirm_token: None,
                            },
                            CancellationToken::new(),
                        )
                        .await
                        .unwrap();
                }
                state = load_state(&core).unwrap();
                assert!(state.mcp_servers[0].enabled);
                assert_eq!(active_mcp_bindings(&core).len(), 1);
            }
            Revocation::Deleted => state.mcp_servers.clear(),
            Revocation::Disabled => state.mcp_servers[0].enabled = false,
            Revocation::ArgumentsChanged | Revocation::CommandChanged => {
                let McpTransport::Stdio { args, command, .. } = &mut state.mcp_servers[0].transport
                else {
                    unreachable!()
                };
                // 保持相同修订号，证明比较覆盖了配置内容，而非只检查一个计数器。
                match revocation {
                    Revocation::ArgumentsChanged => args.push("--new-argument".into()),
                    _ => *command = "sh".into(),
                }
            }
            Revocation::WhileAwaitingApproval => {}
        }
        save_state(&core, &state).unwrap();
        let mut session = wb.open_session(&scope, &id).unwrap();
        let resumed = wb.freeze_prompt_readonly(&scope, &session.events).unwrap();
        assert_eq!(
            original.layer1_prefix_bytes(),
            resumed.layer1_prefix_bytes()
        );
        let mut scheduler =
            ToolBatchScheduler::new(Arc::clone(&core), resumed.frozen_tools().clone());
        if matches!(revocation, Revocation::WhileAwaitingApproval) {
            scheduler =
                scheduler.with_feedback_channel(Arc::new(DisableDuringApproval(Arc::clone(&core))));
        }
        let calls = [StreamToolCall {
            index: 0,
            id: "call_revoked".into(),
            name: "mcp__local__lookup".into(),
            arguments: json!({}),
        }];
        let outcome = scheduler
            .run_batch(
                ToolBatch {
                    session_id: &id,
                    turn_id: "turn_2",
                    calls: &calls,
                },
                &mut session.diary,
                &mut TurnUndoTracker::new("turn_2"),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(outcome.mcp_revoked, "第 {index} 种撤权没有触发首次早停");
        assert!(outcome.stopped.is_none(), "撤权应保留真实的玩家反馈");
        assert!(matches!(
            &outcome.results[..],
            [DiaryEvent::ToolResult { status: ToolResultStatus::Error, content, .. }]
                if content["error"]["message"] == MCP_REVOKED_MESSAGE
        ));
        assert!(!marker.exists(), "撤权检查必须先于启动本地程序");
    }
}

#[tokio::test]
async fn changed_endpoint_path_or_query_revokes_binding_even_on_same_origin() {
    let temp = tempfile::tempdir().unwrap();
    let paths = FsPaths::from_roots(temp.path().join("app"), temp.path().join("data"));
    let core = AppCore::open(paths).unwrap();
    let mut record = local_server(temp.path(), true);
    record.transport = McpTransport::Http {
        url: "https://mcp.invalid/a?scope=old".into(),
        header_keys: Vec::new(),
    };
    let mut state = PluginsFileState {
        mcp_servers: vec![record],
        ..Default::default()
    };
    save_state(&core, &state).unwrap();
    let binding = active_mcp_bindings(&core).remove(0);
    crate::plugins::check_live_mcp_binding(&core, &binding)
        .await
        .unwrap();
    // 凭据可按 origin 绑定，执行授权却必须精确到完整端点；分别改动路径、查询串，保持修订号一致。
    for endpoint in [
        "https://mcp.invalid/b?scope=old",
        "https://mcp.invalid/a?scope=new",
    ] {
        let McpTransport::Http { url, .. } = &mut state.mcp_servers[0].transport else {
            unreachable!()
        };
        *url = endpoint.into();
        save_state(&core, &state).unwrap();
        let error = crate::plugins::check_live_mcp_binding(&core, &binding)
            .await
            .unwrap_err();
        assert_eq!(error.code, dmc_core::ErrorCode::Conflict);
        assert_eq!(error.message, MCP_REVOKED_MESSAGE);
    }
}
