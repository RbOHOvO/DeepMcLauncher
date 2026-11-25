//! Streaming SHA-1 / SHA-256 file hash unit tests.

use std::fs;

use sha1::Sha1;
use sha2::{Digest, Sha256};

use super::*;
use crate::error::ErrorCode;

#[tokio::test]
async fn streaming_hash_sync_and_async_verify_multichunk_payloads() {
    let dir = tempfile::tempdir().unwrap();
    let file_path = dir.path().join("payload.bin");
    let data: Vec<u8> = (0..(150 * 1024)).map(|i| ((i * 37) % 253) as u8).collect();
    fs::write(&file_path, &data).unwrap();

    let expected_sha1 = hex::encode(Sha1::digest(&data));
    let expected_sha256 = hex::encode(Sha256::digest(&data));

    let sha1_spec = HashSpec::Sha1(expected_sha1.to_ascii_uppercase());
    let sha256_spec = HashSpec::Sha256(expected_sha256.clone());

    assert_eq!(
        hash_file_sync(&file_path, &sha1_spec).unwrap(),
        expected_sha1
    );
    assert_eq!(
        hash_file(&file_path, &sha256_spec).await.unwrap(),
        expected_sha256
    );
    assert!(verify_file_hash_sync(&file_path, &sha1_spec).unwrap());
    assert!(verify_file_hash(&file_path, &sha256_spec).await.unwrap());

    let wrong = HashSpec::Sha256("00".repeat(32));
    assert!(!verify_file_hash(&file_path, &wrong).await.unwrap());

    let missing = dir.path().join("missing.bin");
    assert_eq!(
        hash_file(&missing, &sha256_spec).await.unwrap_err().code,
        ErrorCode::NotFound
    );
}
