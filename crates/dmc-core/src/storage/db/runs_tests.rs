//! 停止脱管进程时优先拒绝旧版整秒身份。

use super::*;
use crate::ErrorCode;

#[test]
fn detached_stop_rejects_exact_whole_second_legacy_identity() {
    let second = 1_780_000_000_000_000_000;
    for current in [second, second + 1_000] {
        assert_eq!(
            start_time_matches(second, current).unwrap_err().code,
            ErrorCode::Conflict
        );
    }
    assert!(start_time_matches(second + 1_000, second + 1_000).unwrap());
    assert!(!start_time_matches(second, second + 1_000_000_000).unwrap());
}
