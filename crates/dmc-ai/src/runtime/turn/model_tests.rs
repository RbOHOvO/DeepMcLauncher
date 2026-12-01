//! Confirm partial text survives the parser, stream deltas and diary with its provider status.

use super::*;
use crate::llm_sse::{SseParser, StreamDelta};
use crate::runtime::RunTurnStatus;
use dmc_core::{security::Redactor, storage::FsPaths};

#[test]
fn length_and_filter_replies_mark_stream_and_persist_partial_status() {
    let temp = tempfile::tempdir().unwrap();
    let paths = FsPaths::from_roots(temp.path().join("app"), temp.path().join("data"));
    paths.ensure_app_dirs().unwrap();
    let mut diary =
        SessionDiary::create(&paths, "s", SessionScope::Global, &Redactor::with_home("")).unwrap();
    let mut history = ReplyHistory::default();
    for (reason, status, marker) in [
        ("length", RunTurnStatus::Truncated, "输出上限"),
        ("content_filter", RunTurnStatus::ContentFiltered, "已过滤"),
    ] {
        let mut parser = SseParser::new(CancellationToken::new());
        let choice =
            serde_json::json!({"choices":[{"delta":{"content":"draft"},"finish_reason":reason}]});
        let mut deltas = parser
            .feed(format!("data: {choice}\n\n").as_bytes())
            .unwrap();
        let (response, tail) = parser.finish().unwrap();
        deltas.extend(tail);
        let streamed: String = deltas
            .into_iter()
            .filter_map(|d| match d {
                StreamDelta::Text(text) => Some(text),
                _ => None,
            })
            .collect();
        assert_eq!(streamed, response.text);
        assert!(streamed.contains(marker));
        history
            .record(
                &mut diary,
                "turn",
                ChatCompletion {
                    response,
                    reasoning_context_reset: false,
                    reasoning_redacted: false,
                },
                Duration::ZERO,
            )
            .unwrap();
        assert_eq!(history.incomplete, Some(status));
        let events = crate::diary_resume::read_session(diary.path()).unwrap();
        assert!(
            matches!(events.last(),Some(DiaryEvent::AssistantText{finish_reason:Some(stored),text,..}) if stored==reason && text==&streamed)
        );
    }
}
