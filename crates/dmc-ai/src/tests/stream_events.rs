//! 验证脱敏命中自由文本时仍能解析固定的流式事件协议。

use super::*;

#[test]
fn stream_redaction_preserves_discriminants_and_field_names() {
    let core = AppCore::with_defaults();
    for secret in ["text", "tool_result", "delta", "call_id"] {
        core.redactor().register("test", secret);
    }
    let mut events = core.events().subscribe();
    AiStreamDeltaEvent::new(
        "session",
        "turn",
        AiStreamDelta::Text {
            delta: "text and tool_result".into(),
        },
    )
    .publish(&core);
    let text = events.try_recv().unwrap().payload.clone();
    assert_eq!(text["kind"], "text");
    let decoded: AiStreamDeltaEvent = serde_json::from_value(text).unwrap();
    assert_eq!(
        decoded.delta,
        AiStreamDelta::Text {
            delta: "<REDACTED:test> and <REDACTED:test>".into(),
        }
    );

    let result = AiStreamDeltaEvent::new(
        "session",
        "turn",
        AiStreamDelta::ToolResult {
            tool_name: "provider-call_id".into(),
            call_id: "call_id".into(),
            call_index: 0,
            status: ToolResultStatus::Ok,
            artifact_id: None,
        },
    );
    result.publish(&core);
    let payload = events.try_recv().unwrap().payload.clone();
    assert_eq!(payload["kind"], "tool_result");
    assert_eq!(payload["tool_name"], "provider-<REDACTED:test>");
    assert_eq!(payload["call_id"], "call_id");
    assert!(matches!(
        serde_json::from_value::<AiStreamDeltaEvent>(payload)
            .unwrap()
            .delta,
        AiStreamDelta::ToolResult {
            status: ToolResultStatus::Ok,
            ..
        }
    ));

    AiStreamDeltaEvent::new(
        "session",
        "turn",
        AiStreamDelta::ToolCall {
            call_id: "call".into(),
            call_index: 0,
            tool_name: "provider-call_id".into(),
        },
    )
    .publish(&core);
    let payload = events.try_recv().unwrap().payload.clone();
    assert_eq!(payload["kind"], "tool_call");
    assert_eq!(payload["tool_name"], "provider-<REDACTED:test>");
}
