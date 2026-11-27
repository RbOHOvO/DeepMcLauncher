//! 二级公开元数据缓存、在途单飞合并、独立取消传播与前缀失效单元测试。

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tempfile::tempdir;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

use super::MetaCache;
use crate::error::{DmcError, ErrorCode};
use crate::storage::AppDb;

#[tokio::test]
async fn coalesces_concurrent_fetches_and_persists_across_restarts() {
    let dir = tempdir().unwrap();
    let db = Arc::new(AppDb::open(dir.path().join("app.db")).unwrap());
    let cache = MetaCache::default();
    let calls = Arc::new(AtomicUsize::new(0));
    let gate = Arc::new(Notify::new());

    let fetch = |calls: Arc<AtomicUsize>, gate: Arc<Notify>| {
        move |_cancel: CancellationToken| async move {
            calls.fetch_add(1, Ordering::SeqCst);
            gate.notified().await;
            Ok::<_, DmcError>(vec!["1.21.4".to_owned(), "26.1".to_owned()])
        }
    };

    let c1 = cache.clone();
    let db1 = Arc::clone(&db);
    let calls1 = Arc::clone(&calls);
    let gate1 = Arc::clone(&gate);
    let t1 = tokio::spawn(async move {
        c1.get_or_fetch_json(
            Some(&db1),
            "mc_manifest:mojang",
            Duration::from_secs(300),
            false,
            &CancellationToken::new(),
            |_| true,
            fetch(calls1, gate1),
        )
        .await
    });

    tokio::task::yield_now().await;

    let c2 = cache.clone();
    let db2 = Arc::clone(&db);
    let calls2 = Arc::clone(&calls);
    let gate2 = Arc::clone(&gate);
    let t2 = tokio::spawn(async move {
        c2.get_or_fetch_json(
            Some(&db2),
            "mc_manifest:mojang",
            Duration::from_secs(300),
            false,
            &CancellationToken::new(),
            |_| true,
            fetch(calls2, gate2),
        )
        .await
    });

    tokio::time::sleep(Duration::from_millis(20)).await;
    gate.notify_waiters();

    let (r1, r2) = tokio::join!(t1, t2);
    assert_eq!(r1.unwrap().unwrap(), vec!["1.21.4", "26.1"]);
    assert_eq!(r2.unwrap().unwrap(), vec!["1.21.4", "26.1"]);
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // 模拟冷重启：新建空内存缓存但复用同一 SQLite，仍须 0 网络请求直接命中。
    tokio::time::sleep(Duration::from_millis(20)).await;
    let cold_cache = MetaCache::default();
    let cold_res: Vec<String> = cold_cache
        .get_or_fetch_json(
            Some(&db),
            "mc_manifest:mojang",
            Duration::from_secs(300),
            false,
            &CancellationToken::new(),
            |_| true,
            |_| async { Err(DmcError::network("should not hit network on warm sqlite")) },
        )
        .await
        .unwrap();
    assert_eq!(cold_res, vec!["1.21.4", "26.1"]);
}

#[tokio::test]
async fn cancelling_one_waiter_keeps_peer_alive_and_cancelling_all_aborts_upstream() {
    let cache = MetaCache::default();
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let upstream_cancelled = Arc::new(AtomicUsize::new(0));

    let cancel_a = CancellationToken::new();
    let cancel_b = CancellationToken::new();

    let c1 = cache.clone();
    let ca = cancel_a.clone();
    let e1 = Arc::clone(&entered);
    let r1 = Arc::clone(&release);
    let t1 = tokio::spawn(async move {
        c1.get_or_fetch_json(
            None,
            "loader_raw:neoforge:mojang",
            Duration::from_secs(60),
            false,
            &ca,
            |_| true,
            move |_leader| async move {
                e1.notify_one();
                r1.notified().await;
                Ok::<_, DmcError>(vec!["21.4.1".to_owned()])
            },
        )
        .await
    });

    entered.notified().await;

    let c2 = cache.clone();
    let cb = cancel_b.clone();
    let t2 = tokio::spawn(async move {
        c2.get_or_fetch_json(
            None,
            "loader_raw:neoforge:mojang",
            Duration::from_secs(60),
            false,
            &cb,
            |_: &Vec<String>| true,
            |_| async { unreachable!("must coalesce onto inflight leader") },
        )
        .await
    });

    tokio::time::sleep(Duration::from_millis(15)).await;
    cancel_a.cancel();
    assert_eq!(t1.await.unwrap().unwrap_err().code, ErrorCode::Cancelled);

    release.notify_one();
    assert_eq!(t2.await.unwrap().unwrap(), vec!["21.4.1"]);

    // 单一等待者取消时必须立即传播到上游 leader_cancel。
    let single_cancel = CancellationToken::new();
    let u = Arc::clone(&upstream_cancelled);
    let sc = single_cancel.clone();
    let c3 = cache.clone();
    let started = Arc::new(Notify::new());
    let s1 = Arc::clone(&started);
    let t3 = tokio::spawn(async move {
        c3.get_or_fetch_json(
            None,
            "loader_raw:forge:mojang",
            Duration::from_secs(60),
            false,
            &sc,
            |_| true,
            move |leader| async move {
                s1.notify_one();
                leader.cancelled().await;
                u.fetch_add(1, Ordering::SeqCst);
                Err::<String, _>(DmcError::cancelled("leader aborted"))
            },
        )
        .await
    });
    started.notified().await;
    single_cancel.cancel();
    assert_eq!(t3.await.unwrap().unwrap_err().code, ErrorCode::Cancelled);
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(upstream_cancelled.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn skips_caching_when_predicate_is_false_and_invalidates_by_prefix() {
    let dir = tempdir().unwrap();
    let db = Arc::new(AppDb::open(dir.path().join("app.db")).unwrap());
    let cache = MetaCache::default();

    let calls = Arc::new(AtomicUsize::new(0));
    for _ in 0..2 {
        let c = Arc::clone(&calls);
        let val: String = cache
            .get_or_fetch_json(
                Some(&db),
                "modrinth_search:offline",
                Duration::from_secs(60),
                false,
                &CancellationToken::new(),
                |_| false,
                move |_| async move {
                    let n = c.fetch_add(1, Ordering::SeqCst);
                    Ok(format!("attempt-{n}"))
                },
            )
            .await
            .unwrap();
        assert!(val.starts_with("attempt-"));
    }
    assert_eq!(calls.load(Ordering::SeqCst), 2);

    cache.put_json(
        Some(&db),
        "mc_manifest:bmclapi",
        &"cached-manifest",
        Duration::from_secs(60),
    );
    tokio::time::sleep(Duration::from_millis(20)).await;
    cache.invalidate_mirror_and_network(Some(&db));
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(cache
        .peek_json::<String>(Some(&db), "mc_manifest:bmclapi", Duration::from_secs(60))
        .await
        .is_none());
}
