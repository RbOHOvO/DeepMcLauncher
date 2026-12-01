//! 验证多行数据只解析闭合帧，并在分隔空行或文件末尾报告坏帧。

use serde_json::json;

use super::*;

#[test]
fn multiline_frames_parse_once_across_1_16_256_lines() {
    // 字符串里的括号和转义引号都不能结束根容器。
    let choices = (0..256)
        .map(|_| json!({"delta":{"content":r#"[}] \" }\ "#},"finish_reason":"stop"}).to_string())
        .collect::<Vec<_>>();
    let mut expected = None;
    for lines in [1, 16, 256] {
        let mut parser = SseParser::new(CancellationToken::new());
        let mut deltas = Vec::new();
        for (index, chunk) in choices.chunks(256 / lines).enumerate() {
            let prefix = if index == 0 { r#"{"choices":["# } else { "" };
            let suffix = if index + 1 == lines { "]}" } else { "," };
            let data = format!("data: {prefix}{}{suffix}\n", chunk.join(","));
            deltas.extend(parser.feed(data.as_bytes()).unwrap());
        }
        assert_eq!(parser.parse_attempts, 1, "{lines} data lines");
        let (response, tail) = parser.finish().unwrap();
        deltas.extend(tail);
        let output = (response, deltas);
        if let Some(expected) = &expected {
            assert_eq!(&output, expected);
        } else {
            expected = Some(output);
        }
    }
}

#[test]
fn invalid_multiline_frame_is_reported_at_boundary_or_eof() {
    let input = b"data: {\"choices\":[\ndata: {\"bad\":true}\n";
    let mut parser = SseParser::new(CancellationToken::new());
    parser.feed(input).unwrap();
    assert!(parser.feed(b"\n").is_err());
    let mut parser = SseParser::new(CancellationToken::new());
    parser.feed(input).unwrap();
    assert!(parser.finish().is_err());
}

#[test]
fn multiline_event_and_total_stream_limits_remain_enforced() {
    let mut parser = SseParser::new(CancellationToken::new());
    parser.feed(b"data: [\n").unwrap();
    let continuation = format!("data: {}\n", " ".repeat(MAX_FRAME_BYTES / 2));
    parser.feed(continuation.as_bytes()).unwrap();
    assert!(parser.feed(continuation.as_bytes()).is_err());

    let mut parser = SseParser::new(CancellationToken::new());
    let comment = format!(":{}\n", " ".repeat(MAX_FRAME_BYTES - 2));
    for _ in 0..MAX_RESPONSE_BYTES / MAX_FRAME_BYTES {
        parser.feed(comment.as_bytes()).unwrap();
    }
    assert!(parser.feed(b"\n").is_err());
}

#[test]
fn multiline_first_nested_closer_waits_for_the_root() {
    for chunk_size in [1, 128] {
        let mut parser = SseParser::new(CancellationToken::new());
        let first_line =
            b"data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}\n";
        for chunk in first_line.chunks(chunk_size) {
            parser.feed(chunk).unwrap();
        }
        assert_eq!(parser.parse_attempts, 0);
        for chunk in b"data: ]}\n\n".chunks(chunk_size) {
            parser.feed(chunk).unwrap();
        }
        assert_eq!(parser.parse_attempts, 1);
        assert_eq!(parser.finish().unwrap().0.text, "ok");
    }
}

#[test]
fn single_line_boundary_frame_deserializes_directly_from_borrowed_slice() {
    let mut parser = SseParser::new(CancellationToken::new());
    let frame =
        b"data: {\"choices\":[{\"delta\":{\"content\":\"zero-copy\"}}]}\n\ndata: [DONE]\n\n";
    let deltas = parser.feed(frame).unwrap();
    assert_eq!(deltas, vec![StreamDelta::Text("zero-copy".into())]);
    assert_eq!(parser.parse_attempts, 1);
    assert_eq!(parser.event_capacity(), 0);
    assert_eq!(parser.finish().unwrap().0.text, "zero-copy");
}

#[test]
fn sse_tolerates_null_choices_empty_tool_args_and_surfaces_stream_error_detail() {
    let mut parser = SseParser::new(CancellationToken::new());
    parser
        .feed(
            br#"data: {"choices":null,"usage":{"prompt_tokens":10,"completion_tokens":2,"total_tokens":12}}

data: {"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_0","function":{"name":"instance__list","arguments":""}}]},"finish_reason":"tool_calls"}]}

data: [DONE]

"#,
        )
        .unwrap();
    let (resp, _) = parser.finish().unwrap();
    assert_eq!(resp.tool_calls.len(), 1);
    assert_eq!(resp.tool_calls[0].arguments, json!({}));
    assert_eq!(resp.usage.unwrap().prompt_tokens, 10);

    let mut err_parser = SseParser::new(CancellationToken::new());
    let err = err_parser
        .feed(
            br#"data: {"error":{"message":"server overloaded"}}

"#,
        )
        .unwrap_err();
    assert!(err.message.contains("server overloaded"), "{}", err.message);
}

#[test]
fn sse_handles_reasoning_alias_omitted_index_dedup_id_name_sparse_indices_and_finish_reasons() {
    let mut parser = SseParser::new(CancellationToken::new());
    parser
        .feed(
            r#"data: {"choices":[{"index":0,"delta":{"reasoning":"第一段思考","tool_calls":[{"id":"call_a","function":{"name":"mod__list","arguments":"{\"a\":"}}]},"finish_reason":""}]}

data: {"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_a","function":{"name":"mod__list","arguments":"1}"}},{"index":3,"id":"call_b","function":{"name":"instance__list","arguments":"{}"}}]},"finish_reason":"tool_use"}]}

data: {"choices":[{"index":0,"delta":{},"finish_reason":""}]}

data: [DONE]

"#
            .as_bytes(),
        )
        .unwrap();
    let (resp, _) = parser.finish().unwrap();
    assert_eq!(resp.reasoning_content, "第一段思考");
    assert_eq!(resp.finish_reason.as_deref(), Some("tool_use"));
    assert_eq!(resp.tool_calls.len(), 2);
    assert_eq!(resp.tool_calls[0].index, 0);
    assert_eq!(resp.tool_calls[0].id, "call_a");
    assert_eq!(resp.tool_calls[0].name, "mod__list");
    assert_eq!(resp.tool_calls[0].arguments, json!({"a": 1}));
    assert_eq!(resp.tool_calls[1].index, 1);
    assert_eq!(resp.tool_calls[1].id, "call_b");
    assert_eq!(resp.tool_calls[1].name, "instance__list");
    assert_eq!(resp.tool_calls[1].arguments, json!({}));

    // Empty finish_reason alone must NOT count as a completed stream on EOF.
    let mut incomplete = SseParser::new(CancellationToken::new());
    incomplete
        .feed(b"data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"},\"finish_reason\":\"\"}]}\n\n")
        .unwrap();
    let err = incomplete.finish().unwrap_err();
    assert!(
        err.message.starts_with("模型流式响应提前断开"),
        "{}",
        err.message
    );

    // function_call finish_reason is also accepted for legacy OpenAI-compatible proxies.
    let mut legacy = SseParser::new(CancellationToken::new());
    legacy
        .feed(
            br#"data: {"choices":[{"index":0,"delta":{"tool_calls":[{"index":2,"id":"fc_1","function":{"name":"instance__list","arguments":"{}"}}]},"finish_reason":"function_call"}]}

"#,
        )
        .unwrap();
    let (resp, _) = legacy.finish().unwrap();
    assert_eq!(resp.tool_calls.len(), 1);
    assert_eq!(resp.tool_calls[0].index, 0);
}

#[test]
fn sse_surfaces_non_sse_http_200_json_error_without_retryable_disconnect_prefix() {
    for body in [
        br#"{"error":{"message":"invalid api key","type":"auth_error"}}"#.as_slice(),
        br#"{"code":429,"message":"rate limit exceeded"}"#.as_slice(),
    ] {
        let mut parser = SseParser::new(CancellationToken::new());
        parser.feed(body).unwrap();
        let err = parser.finish().unwrap_err();
        assert!(
            err.message.starts_with("模型供应商返回流式错误："),
            "unexpected error: {}",
            err.message
        );
        assert!(
            !err.message.starts_with("模型流式响应提前断开"),
            "must not be treated as retryable disconnect: {}",
            err.message
        );
    }
}

#[test]
fn mixed_choice_indices_preserve_order_and_validate_ignored_choices() {
    let mut parser = SseParser::default();
    let frame = br#"data: {"choices":[{"index":1,"delta":{"content":"x"}},{"delta":{"content":"a"}},{"index":2},{"index":0,"delta":{"content":"b"},"finish_reason":"stop"}]}

"#;
    assert_eq!(
        parser.feed(frame).unwrap(),
        [StreamDelta::Text("a".into()), StreamDelta::Text("b".into())]
    );
    assert_eq!(parser.finish().unwrap().0.text, "ab");
    let mut parser = SseParser::default();
    assert!(parser
        .feed(b"data: {\"choices\":[{\"index\":1,\"delta\":7}]}\n\n")
        .is_err());
}
