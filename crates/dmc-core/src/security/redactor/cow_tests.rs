//! 验证五出口的借用快路径、逐字节兼容与共享词典修订发布。

use super::{RedactionExit::*, Redactor};
use std::borrow::Cow;

#[test]
fn unmatched_lines_borrow_the_input_across_all_exits() {
    let redactor = Redactor::with_home("/home/player");
    redactor.register("secret", "private_value");
    for exit in [GameLog, ToolResult, SessionJsonl, LlmRequest, CrashExport] {
        for input in [
            "",
            "游戏启动完成\r\n",
            "https://example.org/path?q=email@example.org",
            "https://<REDACTED:proxy_auth>@example.org/game",
            "Bearer <REDACTED:token>",
        ] {
            let output = redactor.redact_for_exit_cow(exit, input);
            assert!(matches!(output, Cow::Borrowed(s) if std::ptr::eq(s, input)));
        }
    }
}

#[test]
fn all_exits_preserve_multibyte_markers_order_and_crlf() {
    let redactor = Redactor::with_home("/home/test");
    redactor.register_batch(&[("short", "测试"), ("long", "测试🔑")]);
    let input = "测试🔑;https://测试:secret@two@proxy:80/a /HOME/TEST\r\nBearer 测试\r\nsk-key";
    let expected = "<REDACTED:long>;https://<REDACTED:proxy_auth>@proxy:80/a <USER_HOME>\r\nBearer <REDACTED:short>\r\n<REDACTED:api_key>";
    for exit in [GameLog, ToolResult, SessionJsonl, LlmRequest, CrashExport] {
        assert_eq!(
            redactor.redact_for_exit_cow(exit, input).as_bytes(),
            expected.as_bytes()
        );
        assert_eq!(
            redactor.redact_for_exit(exit, input).as_bytes(),
            expected.as_bytes()
        );
    }
}

#[test]
fn revision_tracks_published_dictionary_mutations_across_handles() {
    let redactor = Redactor::with_home("");
    let other = redactor.clone();
    assert_eq!(other.revision(), 0);
    redactor.register("token", "first");
    assert_eq!(other.revision(), 1);
    other.register_batch(&[("token", "first"), ("key", "second"), ("key", "third")]);
    assert_eq!(redactor.revision(), 2);
    other.register_batch(&[("ignored", "first"), ("empty", "")]);
    assert_eq!(redactor.revision(), 2);
    assert_eq!(
        redactor.redact_line("first second third"),
        "<REDACTED:token> <REDACTED:key> <REDACTED:key>"
    );
}

#[test]
fn revision_waits_for_inflight_dictionary_write_lock() {
    use std::sync::{mpsc, Arc};
    use std::time::Duration;

    let redactor = Arc::new(Redactor::with_home(""));
    let write_guard = redactor.dictionary.write().unwrap();
    let (tx, rx) = mpsc::channel();
    let reader = Arc::clone(&redactor);
    let handle = std::thread::spawn(move || {
        let rev = reader.revision();
        tx.send(rev).unwrap();
    });

    assert!(rx.recv_timeout(Duration::from_millis(30)).is_err());
    redactor
        .revision
        .fetch_add(1, std::sync::atomic::Ordering::Release);
    drop(write_guard);

    assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), 1);
    handle.join().unwrap();
}

#[test]
fn redactor_recovers_from_poisoned_dictionary_lock_and_handles_unicode_home() {
    let redactor = Redactor::with_home("/Users/Älice");
    redactor.register("token", "secret_val");
    assert_eq!(
        redactor.redact_line("/users/älice/mods"),
        "<USER_HOME>/mods"
    );
    assert_eq!(
        redactor.redact_line("Authorization: Bearer secret_val"),
        "Authorization: Bearer <REDACTED:token>"
    );

    let poisoner = redactor.clone();
    let _ = std::thread::spawn(move || {
        let _guard = poisoner.dictionary.write().unwrap();
        panic!("intentional poison");
    })
    .join();

    // All read/write/stream/revision paths must recover cleanly without cascading panic.
    assert!(redactor.revision() >= 1);
    assert_eq!(
        redactor.redact_line("x secret_val y"),
        "x <REDACTED:token> y"
    );
    redactor.register("api_key", "second_secret");
    assert_eq!(redactor.redact_line("second_secret"), "<REDACTED:api_key>");
    let mut out = Vec::new();
    redactor
        .redact_stream(&b"secret_val second_secret\n"[..], &mut out)
        .unwrap();
    assert_eq!(out, b"<REDACTED:token> <REDACTED:api_key>\n");
}

#[test]
fn structural_prefilter_preserves_case_folding_and_encoded_home_paths() {
    let redactor = Redactor::with_home("/home/player");
    for (input, expected) in [
        ("--AcceſſToKen=x", "--AcceſſToKen=<REDACTED:mc_token>"),
        ("bEaReR\txyz", "bEaReR\t<REDACTED:token>"),
        ("x %2fHOME%2fPlayer", "x <USER_HOME>"),
        (
            "SSH+proxy://u:p@x@y/z",
            "SSH+proxy://<REDACTED:proxy_auth>@y/z",
        ),
    ] {
        assert_eq!(redactor.redact_for_exit_cow(GameLog, input), expected);
    }
}

#[test]
fn bearer_values_preserve_horizontal_separators_and_existing_markers() {
    let redactor = Redactor::with_home("");
    for prefix in ["Bearer ", "bEaReR\t", "BEARER  \t \t"] {
        let line = format!("下载 {prefix}临时值=x\r\n");
        assert_eq!(
            redactor.redact_for_exit_cow(GameLog, &line),
            format!("下载 {prefix}<REDACTED:token>\r\n")
        );
        let masked = format!("{prefix}<REDACTED:previous_2>");
        assert!(matches!(
            redactor.redact_for_exit_cow(GameLog, &masked),
            Cow::Borrowed(_)
        ));
    }
    for line in [
        "Bearer\nvalue",
        "Bearer\u{2002}value",
        "https://example.test/file.jar",
    ] {
        assert!(matches!(
            redactor.redact_for_exit_cow(GameLog, line),
            Cow::Borrowed(_)
        ));
    }
}

/// Run with cargo test --release -p dmc-core --lib benchmark_redactor_lines -- --ignored --nocapture
#[test]
#[ignore = "manual release timing fixture"]
fn benchmark_redactor_lines() {
    use std::hint::black_box;
    use std::time::Instant;

    let redactor = Redactor::with_home("/home/player");
    let secrets: Vec<_> = (0..16)
        .map(|n| format!("SYNTHETIC-SECRET-{n:02}"))
        .collect();
    let entries: Vec<_> = secrets.iter().map(|s| ("value", s.as_str())).collect();
    redactor.register_batch(&entries);
    for (name, line) in [
        (
            "clean",
            "[12:05:36] [Server thread/INFO]: Tick completed in dimension minecraft:overworld",
        ),
        (
            "bearer",
            "[12:05:36] [Server thread/INFO]: Authorization: Bearer synthetic--token",
        ),
        (
            "download",
            "[12:05:36] [Server thread/INFO]: Downloading https://example.test/repository/file.jar",
        ),
    ] {
        let lines: Vec<_> = (0..10_000).map(|i| format!("{line} {i}")).collect();
        let measure = || {
            let start = Instant::now();
            for input in &lines {
                black_box(redactor.redact_for_exit_cow(GameLog, black_box(input)));
            }
            start.elapsed()
        };
        measure();
        let mut times: Vec<_> = (0..51).map(|_| measure()).collect();
        times.sort_unstable();
        eprintln!("{name} (10,000 lines), median {:?}", times[25]);
    }
}

#[test]
fn apostrophe_in_unregistered_url_userinfo_is_redacted() {
    assert_eq!(
        super::exits::redact_urls_cow("http://alice:p'ass@proxy.example:8080"),
        "http://<REDACTED:proxy_auth>@proxy.example:8080"
    );
}
