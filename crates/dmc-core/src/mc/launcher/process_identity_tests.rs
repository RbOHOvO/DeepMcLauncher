//! 内核进程启动时间精度与精确匹配回归测试。

use super::*;

#[test]
fn process_identity_rejects_one_millisecond_drift() {
    let ns = query_proc_start_time_ns(std::process::id()).expect("current process start time");
    assert!(ProcessIdentity::matches_start(ns, ns));
    assert!(!ProcessIdentity::matches_start(ns, ns + 1_000_000));
}

#[cfg(target_os = "macos")]
#[test]
fn macos_process_creation_keeps_microseconds() {
    let sample = || query_proc_start_time_ns(std::process::id()).unwrap();
    let ns = sample();
    assert_eq!(ns, sample());
    assert_eq!(ns % 1_000, 0);
    assert_ne!(ns % 1_000_000_000, 0);
}
