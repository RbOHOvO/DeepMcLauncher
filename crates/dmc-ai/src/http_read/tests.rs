//! Exercise complete, clipped, failed and stalled bodies without a network listener.

use super::*;
use axum::{body::Bytes, http};
use futures_util::stream;
use std::{io, time::Duration};

fn response(body: reqwest::Body) -> Response {
    http::Response::new(body).into()
}

#[tokio::test]
async fn exact_budget_eof_differs_from_clipping_and_partial_transport_failures() {
    let deadline = Instant::now() + Duration::from_secs(3);
    let cancel = CancellationToken::new();
    for (body, status) in [
        ("abc", PreviewStatus::Complete),
        ("abcd", PreviewStatus::BudgetTruncated),
    ] {
        let preview = read_response_preview(response(body.into()), 3, deadline, &cancel).await;
        assert_eq!(preview.bytes, b"abc");
        assert_eq!(preview.status, status);
    }
    let chunks = stream::iter([
        Ok(Bytes::from_static(b"ab")),
        Err(io::Error::other("broken")),
    ]);
    let preview = read_response_preview(
        response(reqwest::Body::wrap_stream(chunks)),
        3,
        deadline,
        &cancel,
    )
    .await;
    assert_eq!(preview.bytes, b"ab");
    assert_eq!(preview.status, PreviewStatus::TransportError);
    assert!(preview.into_web_body().is_err());

    let stalled = stream::pending::<Result<Bytes, io::Error>>();
    let preview = read_response_preview(
        response(reqwest::Body::wrap_stream(stalled)),
        3,
        Instant::now(),
        &cancel,
    )
    .await;
    assert_eq!(preview.status, PreviewStatus::TimedOut);
    assert!(preview.into_web_body().is_err());
}
