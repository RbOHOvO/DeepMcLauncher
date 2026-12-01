//! M3 核心子系统离线单元测试与共用测试数据。

mod diary;
mod dsh_practical;
mod llm;
mod profile_list;
mod prompt;
mod undo;

use std::sync::Arc;

use dmc_core::{
    AiProfileMeta, AppCore, GameSpec, InstanceConfig, LoaderKind, ReasoningReplayPolicy,
};
use serde_json::json;

use crate::compaction::WorkingMemoryCard;
use crate::diary::{DiaryEvent, ToolResultStatus};

#[tokio::test]
async fn workbench_wraps_app_core() {
    let core = Arc::new(AppCore::with_defaults());
    let workbench = crate::AiWorkbench::new(Arc::clone(&core));
    assert_eq!(workbench.core().config_snapshot().await.schema_version, 1);
}

fn user(turn: &str, text: &str) -> DiaryEvent {
    DiaryEvent::UserInput {
        turn_id: turn.to_owned(),
        text: text.to_owned(),
        attached_run_id: None,
        mode: None,
        images: Vec::new(),
        created_at: 1,
    }
}

fn reply(turn: &str, text: &str) -> DiaryEvent {
    DiaryEvent::AssistantText {
        finish_reason: None,
        turn_id: turn.to_owned(),
        text: text.to_owned(),
        usage: None,
        created_at: 1,
    }
}

fn reasoning(turn: &str, text: &str, redacted: bool) -> DiaryEvent {
    DiaryEvent::AssistantReasoning {
        turn_id: turn.to_owned(),
        reasoning_content: text.to_owned(),
        duration_ms: 1,
        redacted,
        created_at: 1,
    }
}

fn call(turn: &str, id: &str, index: usize) -> DiaryEvent {
    DiaryEvent::ToolCall {
        turn_id: turn.to_owned(),
        call_id: id.to_owned(),
        call_index: index,
        tool_name: "instance.list".to_owned(),
        arguments: json!({}),
        created_at: 1,
    }
}

fn result(turn: &str, id: &str, index: usize) -> DiaryEvent {
    DiaryEvent::ToolResult {
        turn_id: turn.to_owned(),
        call_id: id.to_owned(),
        call_index: index,
        status: ToolResultStatus::Ok,
        synthetic: false,
        content: json!({"ok": true}),
        artifact_id: None,
        created_at: 1,
    }
}

fn card() -> WorkingMemoryCard {
    WorkingMemoryCard {
        current_instance: Some("instance-a".into()),
        active_clone: Some("clone-a".into()),
        active_runs: vec!["run-a".into()],
        core_problem_and_inspection: "缺少依赖".into(),
        tried_and_failed: vec!["已排除 JVM 版本不匹配".into()],
        next_plan: "核对依赖版本".into(),
    }
}

pub(super) fn profile(policy: ReasoningReplayPolicy) -> AiProfileMeta {
    AiProfileMeta {
        id: "provider".into(),
        name: "DeepSeek".into(),
        base_url: "https://example.test/v1".into(),
        model_id: "deepseek-reasoner".into(),
        cred_key: "provider:key".into(),
        role: "primary".into(),
        context_window: 65_536,
        reasoning_replay_policy: policy,
        is_active: true,
    }
}

pub(super) fn instance(id: &str) -> InstanceConfig {
    InstanceConfig::new(
        id,
        "测试版本",
        "2026-11-25T00:00:00Z",
        GameSpec {
            mc_version: "1.21.1".into(),
            loader: LoaderKind::Fabric,
            loader_version: "0.16.10".into(),
        },
    )
}
