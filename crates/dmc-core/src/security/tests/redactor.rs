//! Redaction tests for secrets, multi-URLs, JSON trees, paths and bounded output streams.

use std::io::Read;

use super::*;

#[test]
fn spec_vectors_are_identical_across_all_five_exits_and_streams() {
    let redactor = Redactor::with_home(r"C:\Users\张三");
    redactor.register("secret", "sk-abc123");
    redactor.register("secret", "sk-abc123XYZ999");
    let vectors = [
        ("key=sk-abc123XYZ999", "key=<REDACTED:secret>"),
        (
            "--accessToken eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.sig_part_12345",
            "--accessToken <REDACTED:mc_token>",
        ),
        (
            "proxy=http://user:p@ss@proxy:8080 Authorization: Bearer tok_98765",
            "proxy=http://<REDACTED:proxy_auth>@proxy:8080 Authorization: Bearer <REDACTED:token>",
        ),
        (r"c:\UsErS\张三\mods", r"<USER_HOME>\mods"),
        (r#"{"p":"C:\\Users\\张三"}"#, r#"{"p":"<USER_HOME>"}"#),
        (
            "file:///C:/Users/%E5%BC%A0%E4%B8%89/a",
            "file:///<USER_HOME>/a",
        ),
        ("c%3a%5cusers%5c%e5%bc%a0%e4%b8%89", "<USER_HOME>"),
    ];
    use RedactionExit::*;
    for (input, expected) in vectors {
        for exit in [GameLog, ToolResult, SessionJsonl, LlmRequest, CrashExport] {
            assert_eq!(redactor.redact_for_exit(exit, input), expected);
        }
        let mut stream = Vec::new();
        redactor
            .redact_stream(
                std::io::BufReader::with_capacity(1, input.as_bytes()),
                &mut stream,
            )
            .unwrap();
        assert_eq!(stream, expected.as_bytes());
    }
}

#[test]
fn streams_multiline_secrets_across_reads_using_leftmost_longest() {
    struct Chunked<'a> {
        bytes: &'a [u8],
        size: usize,
    }
    impl Read for Chunked<'_> {
        fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
            let capacity = buffer.len().min(self.size);
            self.bytes.read(&mut buffer[..capacity])
        }
    }

    let redactor = Redactor::with_home("");
    let shorter = "BEGIN\r\n秘密";
    let pem = format!("{shorter}\n{}\nEND", "a".repeat(9000));
    redactor.register("short", shorter);
    redactor.register("pem", &pem);
    let input = format!("before\r\n{pem}\r\nBearer abc\n{shorter}");
    let expected = "before\r\n<REDACTED:pem>\r\nBearer <REDACTED:token>\n<REDACTED:short>";
    assert_eq!(redactor.redact_line(&input), expected);
    for size in [1, 11, 8192] {
        let mut output = Vec::new();
        redactor
            .redact_stream(
                Chunked {
                    bytes: input.as_bytes(),
                    size,
                },
                &mut output,
            )
            .unwrap();
        assert_eq!(output, expected.as_bytes());
    }
}

#[test]
fn shared_registrations_preserve_the_registered_tag_and_url_host() {
    let redactor = Redactor::with_home("");
    let other = redactor.clone();
    std::thread::spawn(move || other.register("session_token", "registered_value"))
        .join()
        .unwrap();
    assert_eq!(
        redactor.redact_line("Bearer registered_value"),
        "Bearer <REDACTED:session_token>"
    );
    assert_eq!(
        redactor.redact_line("socks5h://registered_value:p@x@[::1]:88?q=a@b"),
        "socks5h://<REDACTED:proxy_auth>@[::1]:88?q=a@b"
    );
    assert_eq!(
        redactor.redact_line("Bearer registered_value_suffix"),
        "Bearer <REDACTED:token>"
    );
    assert_eq!(redactor.redact_line("ghp_example123"), "<REDACTED:token>");
    assert!(!format!("{redactor:?}").contains("registered_value"));
}

#[test]
fn strips_wild_tokens_before_writing_even_a_final_unterminated_line() {
    let redactor = Redactor::with_home("");
    let input = b"eyJabc.payload.signature\xff\r\nsk-example_key\n[\"--accessToken\", \"value\"]";
    let mut output = Vec::new();
    redactor.redact_stream(&input[..], &mut output).unwrap();
    assert_eq!(
        String::from_utf8(output).unwrap(),
        "<REDACTED:jwt>�\r\n<REDACTED:api_key>\n[\"--accessToken\", \"<REDACTED:mc_token>\"]"
    );
}

#[test]
fn batch_registration_multi_url_json_tree_and_oversized_line_budget() {
    let redactor = Redactor::with_home("/Users/alice");
    let quoted_secret = r#"pa"ss\word_secret"#;
    redactor.register_batch(&[
        ("proxy_user", "corp_proxy_user"),
        ("proxy_auth", quoted_secret),
        ("proxy_user", "corp_proxy_user"),
        ("", ""),
    ]);

    // C4: Multiple URLs in one text string + single URL helper.
    let multi_urls = "u1=http://u1:p@1@10.0.0.1:8080/a u2=socks5h://u2:p@2@[::1]:1080?x=y@z";
    assert_eq!(
        redact_urls_in_text(multi_urls),
        "u1=http://<REDACTED:proxy_auth>@10.0.0.1:8080/a u2=socks5h://<REDACTED:proxy_auth>@[::1]:1080?x=y@z"
    );
    assert_eq!(
        redact_single_url("https://alice:s@cr@t@example.com:8443/v1?q=1@2"),
        "https://<REDACTED:proxy_auth>@example.com:8443/v1?q=1@2"
    );

    // A23: JSON values with quotes/backslashes are scrubbed BEFORE JSON string escaping.
    let mut json_val = serde_json::json!({
        "auth": quoted_secret,
        "user": "corp_proxy_user",
        "nested": ["/Users/alice/mods/a.jar"],
        "/Users/alice/secret_key": "Bearer raw_tok_123"
    });
    redactor.redact_json_value(&mut json_val);
    let encoded_json = serde_json::to_string(&json_val).unwrap();
    assert!(!encoded_json.contains("pa\\\"ss"));
    assert!(!encoded_json.contains("corp_proxy_user"));
    assert!(!encoded_json.contains("/Users/alice"));
    assert!(!encoded_json.contains("raw_tok_123"));
    assert_eq!(json_val["auth"], "<REDACTED:proxy_auth>");
    assert_eq!(json_val["user"], "<REDACTED:proxy_user>");
    assert_eq!(
        json_val["<USER_HOME>/secret_key"],
        "Bearer <REDACTED:token>"
    );

    // B5: Oversized line (> 64 KiB) drains safely without leaking secrets at the 64 KiB boundary.
    let mut giant = vec![b'x'; MAX_STREAM_LINE_BYTES - 8];
    giant.extend_from_slice(b"http://leak_user:leak_pass@proxy.local:8080/end");
    giant.extend_from_slice(&[b'y'; 4096]);
    giant.extend_from_slice(b"\r\nok Bearer tail_token_999\n");

    let mut out = Vec::new();
    redactor.redact_reader(&giant[..], &mut out).unwrap();
    let out_str = String::from_utf8(out).unwrap();
    assert!(!out_str.contains("leak_user"));
    assert!(!out_str.contains("leak_pass"));
    assert!(!out_str.contains("tail_token_999"));
    assert_eq!(
        out_str,
        "<REDACTED:oversized_line>\r\nok Bearer <REDACTED:token>\n"
    );
}

#[test]
fn oversized_stream_lines_preserve_split_crlf_and_unterminated_eof() {
    let redactor = Redactor::with_home("");
    // Put CR at the very end of a read, both at the budget and after discarding has begun.
    for length_before_lf in [MAX_STREAM_LINE_BYTES, 2 * MAX_STREAM_LINE_BYTES] {
        let mut input = vec![b'x'; length_before_lf - 1];
        input.extend_from_slice(b"\r\nnext\n");
        input.extend(std::iter::repeat_n(b'y', MAX_STREAM_LINE_BYTES + 1));
        let mut out = Vec::new();
        redactor.redact_stream(input.as_slice(), &mut out).unwrap();
        assert_eq!(
            out,
            b"<REDACTED:oversized_line>\r\nnext\n<REDACTED:oversized_line>"
        );
    }
}

#[test]
fn failed_or_poisoned_matcher_build_never_publishes_partial_dictionary_state() {
    let redactor = Redactor::with_home("");
    redactor
        .try_register("token", "initial_secret_111")
        .unwrap();
    let rev_before = redactor.revision();

    // 1. Fallible build failure leaves entries, matcher, and revision untouched.
    let err = redactor
        .try_register_batch_with(&[("api_key", "uncommitted_secret_222")], |_| {
            Err("simulated automaton capacity overflow".into())
        })
        .unwrap_err();
    assert_eq!(err.code, crate::ErrorCode::InternalError);
    assert!(!err.message.contains("uncommitted_secret_222"));
    assert_eq!(redactor.revision(), rev_before);
    assert_eq!(
        redactor.redact_line("keep initial_secret_111"),
        "keep <REDACTED:token>"
    );

    // 2. Panic inside matcher build while holding write lock poisons RwLock, yet still leaves no partial entry.
    let poisoned = redactor.clone();
    let unwind = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let _ = poisoned.try_register_batch_with(&[("api_key", "uncommitted_secret_222")], |_| {
            panic!("simulated panic during matcher build");
        });
    }));
    assert!(unwind.is_err());
    assert_eq!(redactor.revision(), rev_before);

    // 3. Subsequent retry MUST NOT hit `all_known` early return and must publish & redact properly.
    redactor
        .try_register("api_key", "uncommitted_secret_222")
        .unwrap();
    assert_eq!(redactor.revision(), rev_before + 1);
    assert_eq!(
        redactor.redact_line("both initial_secret_111 and uncommitted_secret_222"),
        "both <REDACTED:token> and <REDACTED:api_key>"
    );
}

#[test]
fn redact_json_value_disambiguates_colliding_redacted_keys_without_dropping_fields() {
    let redactor = Redactor::with_home("/Users/alice");
    redactor.register_batch(&[
        ("api_key", "secret_key_alpha"),
        ("api_key", "secret_key_beta"),
        ("api_key", "secret_key_gamma"),
    ]);

    let mut payload = serde_json::json!({
        "<REDACTED:api_key>": "preexisting_masked",
        "secret_key_alpha": "val_a",
        "secret_key_beta": "val_b",
        "secret_key_gamma": "val_c",
        "normal_key": "ok"
    });
    redactor.redact_json_value_for_exit(RedactionExit::ToolResult, &mut payload);
    let obj = payload.as_object().unwrap();
    assert_eq!(obj.len(), 5, "colliding redacted keys must not overwrite");
    assert_eq!(obj["<REDACTED:api_key>"], "preexisting_masked");
    assert_eq!(obj["<REDACTED:api_key>#2"], "val_a");
    assert_eq!(obj["<REDACTED:api_key>#3"], "val_b");
    assert_eq!(obj["<REDACTED:api_key>#4"], "val_c");
    assert_eq!(obj["normal_key"], "ok");
    let serialized = serde_json::to_string(&payload).unwrap();
    assert!(!serialized.contains("secret_key_"));
}

#[test]
fn redact_window_atomic_prevents_boundary_leak_after_concurrent_longer_secret_registration() {
    use crate::security::redactor::WindowSliceSpec;

    let redactor = Redactor::default();
    // Simulate `decoded_window` taken when `max_pat == 0` (`win_start = 0`, `clipped_before = true`),
    // followed by concurrent registration of a longer multiline secret before `redact_window_atomic`.
    let multiline_secret = "HEAD_BEFORE\nTAIL_SECRET_778899";
    let window_bytes =
        b"TAIL_SECRET_778899\npadding_after_boundary_zone_0123456789\nsafe_visible_line\n";
    redactor.try_register("api_key", multiline_secret).unwrap();

    let (scrubbed, keep_last) = redactor
        .redact_window_atomic(WindowSliceSpec {
            full: window_bytes,
            win_start: 0,
            win_end: window_bytes.len(),
            clipped_before: true,
            clipped_after: false,
            skip_partial_start: false,
            keep_last_if_unclipped: true,
        })
        .expect("safe tail line remains after undecidable boundary omission");
    assert!(keep_last);
    let text = String::from_utf8(scrubbed).unwrap();
    assert!(!text.contains("TAIL_SECRET_778899"));
    assert_eq!(text, "safe_visible_line\n");
}
