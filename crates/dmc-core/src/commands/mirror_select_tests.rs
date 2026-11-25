//! 无需监听端口的镜像关闭与故障切换测试。

use std::future::pending;

use super::*;

#[tokio::test]
async fn disabling_inflight_bmclapi_switches_to_mojang() {
    let mirrors = MirrorRegistry::default();
    let cancel = CancellationToken::new();
    let entered = tokio::sync::Notify::new();
    let request = with_mc_mirror(&mirrors, &cancel, |mirror| {
        let entered = &entered;
        Some(async move {
            if mirror.mirror.id() == "bmclapi" {
                entered.notify_one();
                pending::<DmcResult<()>>().await?;
            }
            Ok(mirror.mirror.id())
        })
    });
    let disable = async {
        entered.notified().await;
        assert!(mirrors.set_mirror_enabled("bmclapi", false));
    };
    let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(1), async {
        tokio::join!(request, disable)
    })
    .await
    .unwrap();
    assert_eq!(result.unwrap(), "mojang");
}
