//! 验证 tar 归档预算包含头、块填充、长路径与结束块。

use super::*;
use crate::ErrorCode;

#[test]
fn config_archive_budget_honors_tar_padding_long_names_and_eof() {
    let long = format!("config/{}", "a".repeat(102));
    let max = MAX_CONFIG_BYTES;
    let fixed = [("config/b", max), ("config/c", max), ("config/d", max)];
    // 五个头（含长路径）加一个长路径数据块，再加两个归档结束块。
    let remainder = max - 8 * 512;
    check_config_archive(fixed.into_iter().chain([(long.as_str(), remainder)])).unwrap();
    assert_eq!(
        check_config_archive(fixed.into_iter().chain([(long.as_str(), remainder + 1)]))
            .unwrap_err()
            .code,
        ErrorCode::InvalidParams
    );
}
