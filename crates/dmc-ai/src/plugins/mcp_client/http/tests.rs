//! Exercise the notification acknowledgement before the next MCP request can be issued.

use super::*;

#[tokio::test]
async fn initialized_requires_success_and_an_intact_transport() {
    let cancel = CancellationToken::new();
    let deadline = TokioInstant::now() + Duration::from_secs(3);
    for status in [202, 307, 401, 500] {
        let resp = axum::http::Response::builder()
            .status(status)
            .body("")
            .unwrap()
            .into();
        let result =
            accept_response(resp, None, deadline, &cancel, &mut WireBudget::default()).await;
        if status == 202 {
            assert!(result.unwrap().1.is_none());
        } else {
            assert!(result.unwrap_err().message.contains(&status.to_string()));
        }
    }
    let stream =
        futures_util::stream::iter([Err::<Vec<u8>, _>(std::io::Error::other("broken pipe"))]);
    let resp = axum::http::Response::builder()
        .status(202)
        .body(reqwest::Body::wrap_stream(stream))
        .unwrap()
        .into();
    assert!(
        accept_response(resp, None, deadline, &cancel, &mut WireBudget::default())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn expired_initialize_deadline_blocks_followup_rpc_before_transport() {
    let cancel = CancellationToken::new();
    let session = HttpSession {
        client: reqwest::Client::new(),
        url: "invalid-url",
        headers: HeaderMap::new(),
        sid: Some("test".into()),
        cancel: &cancel,
        deadline: TokioInstant::now(),
    };
    for (body, id) in [
        (initialized_notification(), None),
        (tools_call_payload(2, "test", &Value::Null), Some(2)),
    ] {
        let err = session
            .send(&body, id, &mut WireBudget::default())
            .await
            .unwrap_err();
        assert!(err.message.contains("超时"));
    }
}
