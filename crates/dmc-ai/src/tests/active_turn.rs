//! 验证等待方取消时，任务仍拥有活跃轮次登记直至结账完成。

use super::*;
use tokio::sync::oneshot;

#[tokio::test]
async fn dropping_turn_waiter_cancels_before_the_task_releases_registration() {
    let id = "active_turn".to_owned();
    let cancel = CancellationToken::new();
    let map = Arc::new(StdMutex::new(BTreeMap::from([(
        id.clone(),
        SessionOpState::Running(cancel.clone()),
    )])));
    let active = ActiveTurnGuard {
        map: Arc::clone(&map),
        session_id: id.clone(),
    };
    let (start_tx, start_rx) = oneshot::channel();
    let (observed_tx, observed_rx) = oneshot::channel();
    let (settle_tx, settle_rx) = oneshot::channel();
    let task_cancel = cancel.clone();
    let mut waiter = Box::pin(await_turn(active, cancel.clone(), async move {
        start_tx.send(()).unwrap();
        task_cancel.cancelled().await;
        observed_tx.send(()).unwrap();
        settle_rx.await.unwrap();
        Ok(())
    }));
    tokio::select! {
        _ = &mut waiter => panic!("轮次在结账前完成"),
        start = start_rx => start.unwrap(),
    }
    drop(waiter);
    assert!(cancel.is_cancelled());
    observed_rx.await.unwrap();
    assert!(map.lock().unwrap().contains_key(&id));
    settle_tx.send(()).unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while map.lock().unwrap().contains_key(&id) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}
