//! 一次流式读取计算模组的 SHA-256 及调用方需要的额外指纹。

use std::io::Read;

use sha2::{Digest, Sha256};

use crate::DmcResult;

/// 返回 SHA-256 和总字节数，同步将每一块交给所需的其他摘要算法。
pub(crate) fn hash_mod_stream(
    mut reader: impl Read,
    mut additional: impl FnMut(&[u8]),
) -> DmcResult<(String, u64)> {
    let mut sha256 = Sha256::new();
    let mut size = 0;
    let mut buffer = vec![0; crate::storage::HASH_BUFFER_BYTES];
    loop {
        let n = match reader.read(&mut buffer) {
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            result => result?,
        };
        if n == 0 {
            break;
        }
        let chunk = &buffer[..n];
        sha256.update(chunk);
        additional(chunk);
        size += n as u64;
    }
    Ok((hex::encode(sha256.finalize()), size))
}
