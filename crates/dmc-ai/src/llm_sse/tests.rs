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
