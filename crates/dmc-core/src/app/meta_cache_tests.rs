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

#[tokio::test]
async fn ram_cache_enforces_byte_budget_and_skips_oversized_entries() {
    let cache = MetaCache::default();
    // 5 MiB payload exceeds single-entry RAM cap (4 MiB) and must not be retained in RAM.
    let huge = "x".repeat(5 * 1024 * 1024);
    cache.put_json(None, "oversized_entry", &huge, Duration::from_secs(60));
    assert!(cache
        .peek_json::<String>(None, "oversized_entry", Duration::from_secs(60))
        .await
        .is_none());

    // 10 entries of 2 MiB each exceed 16 MiB total budget -> oldest entries evicted, newest kept.
    let chunk = "y".repeat(2 * 1024 * 1024);
    for i in 0..10u64 {
        cache.put_json(
            None,
            &format!("bulk_{i}"),
            &chunk,
            Duration::from_secs(60 + i),
        );
    }
    assert!(cache
        .peek_json::<String>(None, "bulk_0", Duration::from_secs(60))
        .await
        .is_none());
    assert!(cache
        .peek_json::<String>(None, "bulk_9", Duration::from_secs(60))
        .await
        .is_some());
}

#[tokio::test]
async fn force_refresh_generation_prevents_stale_leader_from_overwriting_ram_or_sqlite() {
    let dir = tempdir().unwrap();
    let db = Arc::new(AppDb::open(dir.path().join("app.db")).unwrap());
    let cache = MetaCache::default();

    let slow_started = Arc::new(Notify::new());
    let slow_release = Arc::new(Notify::new());

    // 1. Start initial leader (gen 1) that stalls while a waiter remains attached.
    let c1 = cache.clone();
    let db1 = Arc::clone(&db);
    let s_started = Arc::clone(&slow_started);
    let s_release = Arc::clone(&slow_release);
    let waiter_1 = tokio::spawn(async move {
        c1.get_or_fetch_json(
            Some(&db1),
            "mc_manifest:gen_race",
            Duration::from_secs(300),
            false,
            &CancellationToken::new(),
            |_| true,
            move |_cancel| async move {
                s_started.notify_one();
                s_release.notified().await;
                Ok::<_, DmcError>(vec!["stale-v1".to_owned()])
            },
        )
        .await
    });

    slow_started.notified().await;

    // 2. Trigger force_refresh (bumps generation) and let the new leader finish and publish first.
    let fresh: Vec<String> = cache
        .get_or_fetch_json(
            Some(&db),
            "mc_manifest:gen_race",
            Duration::from_secs(300),
            true,
            &CancellationToken::new(),
            |_| true,
            |_cancel| async move { Ok::<_, DmcError>(vec!["fresh-v2".to_owned()]) },
        )
        .await
        .unwrap();
    assert_eq!(fresh, vec!["fresh-v2"]);

    // 3. Release the older leader: original waiter still receives its result,
    //    but neither RAM nor SQLite may be overwritten with "stale-v1".
    slow_release.notify_one();
    let stale_for_original_waiter = waiter_1.await.unwrap().unwrap();
    assert_eq!(stale_for_original_waiter, vec!["stale-v1"]);

    tokio::time::sleep(Duration::from_millis(40)).await;

    let ram_val: Vec<String> = cache
        .peek_json(None, "mc_manifest:gen_race", Duration::from_secs(300))
        .await
        .expect("RAM tier must keep fresh-v2");
    assert_eq!(ram_val, vec!["fresh-v2"]);

    let cold_cache = MetaCache::default();
    let sqlite_val: Vec<String> = cold_cache
        .peek_json(Some(&db), "mc_manifest:gen_race", Duration::from_secs(300))
        .await
        .expect("SQLite tier must keep fresh-v2");
    assert_eq!(sqlite_val, vec!["fresh-v2"]);
}

#[tokio::test]
async fn p1_c_concurrent_reader_during_force_refresh_joins_leader_and_never_resurrects_sqlite() {
    let dir = tempdir().unwrap();
    let db = Arc::new(AppDb::open(dir.path().join("app.db")).unwrap());
    let cache = MetaCache::default();

    // Seed v0 in both RAM and SQLite.
    cache.put_json(
        Some(&db),
        "mc_manifest:p1c_race",
        &vec!["stale-v0".to_owned()],
        Duration::from_secs(300),
    );
    tokio::time::sleep(Duration::from_millis(30)).await;

    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let c_refresh = cache.clone();
    let db_refresh = Arc::clone(&db);
    let e_srv = Arc::clone(&entered);
    let r_srv = Arc::clone(&release);
    let refresh_task = tokio::spawn(async move {
        c_refresh
            .get_or_fetch_json(
                Some(&db_refresh),
                "mc_manifest:p1c_race",
                Duration::from_secs(300),
                true,
                &CancellationToken::new(),
                |_| true,
                move |_cancel| async move {
                    e_srv.notify_one();
                    r_srv.notified().await;
                    Ok::<_, DmcError>(vec!["fresh-v2".to_owned()])
                },
            )
            .await
    });

    entered.notified().await;

    // While force_refresh leader is in-flight, peek_json must NOT resurrect stale SQLite v0 into RAM,
    // and concurrent force_refresh=false reader must join the leader and receive fresh-v2!
    assert!(cache
        .peek_json::<Vec<String>>(Some(&db), "mc_manifest:p1c_race", Duration::from_secs(300))
        .await
        .is_none());

    let c_reader = cache.clone();
    let db_reader = Arc::clone(&db);
    let reader_task = tokio::spawn(async move {
        c_reader
            .get_or_fetch_json::<Vec<String>, _, _>(
                Some(&db_reader),
                "mc_manifest:p1c_race",
                Duration::from_secs(300),
                false,
                &CancellationToken::new(),
                |_| true,
                |_cancel| async move {
                    Err::<Vec<String>, DmcError>(DmcError::internal(
                        "reader must coalesce onto force_refresh leader",
                    ))
                },
            )
            .await
    });
    tokio::task::yield_now().await;
    release.notify_one();

    assert_eq!(refresh_task.await.unwrap().unwrap(), vec!["fresh-v2"]);
    assert_eq!(reader_task.await.unwrap().unwrap(), vec!["fresh-v2"]);
    assert_eq!(
        cache
            .peek_json::<Vec<String>>(None, "mc_manifest:p1c_race", Duration::from_secs(300))
            .await
            .unwrap(),
        vec!["fresh-v2"]
    );
}

#[tokio::test]
async fn new_generation_cannot_promote_a_pre_invalidation_sqlite_row() {
    let dir = tempdir().unwrap();
    let db = Arc::new(AppDb::open(dir.path().join("app.db")).unwrap());
    let cache = MetaCache::default();
    db.set_with_ttl("meta_v1:cf_project:test", "123", None)
        .unwrap();
    cache.invalidate_prefix(Some(&db), "cf_project:");
    assert!(db.get("meta_v1:cf_project:test").unwrap().is_none());
    assert_eq!(
        cache
            .peek_json::<u32>(Some(&db), "cf_project:test", Duration::from_secs(60))
            .await,
        None
    );
}

#[tokio::test]
async fn failed_sqlite_delete_keeps_old_metadata_out_of_ram() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("app.db");
    let db = Arc::new(AppDb::open(&path).unwrap());
    db.set_with_ttl("meta_v1:cf_project:test", "123", None)
        .unwrap();
    let conn = rusqlite::Connection::open(path).unwrap();
    conn.execute_batch("CREATE TRIGGER hold_metadata BEFORE DELETE ON cache_kv BEGIN SELECT RAISE(FAIL, 'busy'); END").unwrap();
    let cache = MetaCache::default();
    cache.invalidate_prefix(Some(&db), "cf_project:");
    assert!(db.get("meta_v1:cf_project:test").unwrap().is_some());
    assert!(cache
        .peek_json::<u32>(Some(&db), "cf_project:test", Duration::from_secs(60))
        .await
        .is_none());
}
