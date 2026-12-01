//! 正式版本运行时审批指纹与按数据根隔离的持久化键。

use sha2::{Digest, Sha256};

use super::FsPaths;
use crate::{JavaMode, RuntimeSpec};

pub(super) fn approved_runtime_fields(runtime: &RuntimeSpec) -> (&JavaMode, &str, &[String]) {
    (
        &runtime.java_mode,
        &runtime.java_path,
        &runtime.extra_jvm_args,
    )
}

pub(crate) fn runtime_fingerprint_sha256(runtime: &RuntimeSpec) -> String {
    // JSON 数组保留参数的顺序、边界和每一个字符。
    let bytes = serde_json::to_vec(&approved_runtime_fields(runtime))
        .expect("runtime fields serialize to JSON");
    hex::encode(Sha256::digest(bytes))
}

pub(crate) fn trust_key(paths: &FsPaths, id: &str) -> String {
    // app.db 在 AppDir；切换 DataRoot 后，同名版本应单独授权。
    let root = Sha256::digest(paths.data_root.as_os_str().as_encoded_bytes());
    format!("l3_launch_trust:{}:{id}", hex::encode(root))
}
