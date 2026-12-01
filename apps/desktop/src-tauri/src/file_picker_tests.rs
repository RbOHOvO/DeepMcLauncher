//! Verify abandoned picker handles expire without another picker request.

use super::*;

#[tokio::test]
async fn picker_sweeper_releases_abandoned_ticket_without_traffic() {
    let tmp = tempfile::tempdir().unwrap();
    let store = PickedDirTickets::default();
    let chosen = tmp.path().join("selected");
    let moved = tmp.path().join("moved");
    std::fs::create_dir(&chosen).unwrap();
    let now = Instant::now();
    store.issue(&chosen, now).unwrap();
    store.0.lock().unwrap().front_mut().unwrap().expires = now;
    #[cfg(windows)]
    assert!(std::fs::rename(&chosen, &moved).is_err());
    let shutdown = CancellationToken::new();
    store.spawn_sweeper(shutdown.clone(), Duration::from_millis(5));
    tokio::time::timeout(Duration::from_secs(2), async {
        while !store.0.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    shutdown.cancel();
    std::fs::rename(&chosen, &moved).unwrap();
}
