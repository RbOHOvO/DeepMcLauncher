//! 离线客户端跨调用复用分派器的测试。

use super::*;

#[tokio::test]
async fn offline_calls_reuse_the_same_dispatcher() {
    let temporary = tempfile::tempdir().unwrap();
    let paths = FsPaths::from_roots(temporary.path().join("app"), temporary.path().join("data"));
    let cancel = CancellationToken::new();
    let client = DmcClient::connect(paths, &cancel).await.unwrap();
    assert_eq!(client.mode(), "offline");
    assert!(client.offline.get().is_none());
    client.status(cancel.clone()).await.unwrap();
    let dispatcher = client.offline.get().unwrap();
    client.status(cancel).await.unwrap();
    assert!(std::ptr::eq(dispatcher, client.offline.get().unwrap()));
}
