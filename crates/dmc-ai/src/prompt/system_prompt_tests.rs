//! 锁住拆行之前的系统规则字节，防止排版意外破坏供应商缓存前缀。

use sha2::{Digest, Sha256};

#[test]
fn static_prompt_preserves_original_utf8_bytes() {
    let bytes = super::SYSTEM_PROMPT.as_bytes();
    assert_eq!(bytes.len(), 2783);
    assert_eq!(
        hex::encode(Sha256::digest(bytes)),
        "f912093d1d2160144126af7d7e3872eb270ce3ffef1ac638e898b523d5a25d13"
    );
}
