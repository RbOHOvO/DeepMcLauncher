//! A responsive stream may exceed the header deadline while continuing to make progress.

use super::*;
use std::time::Duration;

#[tokio::test]
async fn long_java_body_outlives_header_deadline() {
    let stream = futures_util::stream::iter(*b"abc").then(|byte| async move {
        tokio::time::sleep(Duration::from_millis(15)).await;
        Ok::<_, std::io::Error>(bytes::Bytes::from(vec![byte]))
    });
    let response = axum::http::Response::new(reqwest::Body::wrap_stream(stream)).into();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("java.zip");
    receive_archive(
        std::future::ready(Ok(response)),
        "https://test.invalid/java",
        &path,
        Some(&hex::encode(Sha256::digest(b"abc"))),
        &CancellationToken::new(),
        Duration::from_millis(5),
    )
    .await
    .unwrap();
    assert_eq!(tokio::fs::read(path).await.unwrap(), b"abc");
}
