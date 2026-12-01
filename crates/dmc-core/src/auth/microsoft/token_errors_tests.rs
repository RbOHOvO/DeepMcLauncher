//! Over-budget, syntactically valid OAuth and XSTS errors must stay unclassified.

use super::*;

#[tokio::test]
async fn oversized_error_bodies_cannot_trigger_oauth_or_xbox_special_cases() {
    fn response(fields: &str) -> reqwest::Response {
        let body = format!(
            "{{{fields},\"extra\":\"{}\"}}",
            "x".repeat(crate::auth::MAX_AUTH_JSON_BYTES)
        );
        axum::http::Response::builder()
            .status(400)
            .body(reqwest::Body::from(body))
            .unwrap()
            .into()
    }
    let oauth = oauth_error(response(r#""error":"authorization_pending""#), "OAuth").await;
    assert!(matches!(oauth, OAuthError::Other(_)));
    let xbox = xbox_error(response(r#""XErr":2148916233"#), "XSTS").await;
    assert!(xbox.message.contains("400"));
}
