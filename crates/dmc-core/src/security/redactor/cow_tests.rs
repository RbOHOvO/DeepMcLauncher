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
