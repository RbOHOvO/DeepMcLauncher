//! Redaction tests for secrets, paths and output streams.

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
