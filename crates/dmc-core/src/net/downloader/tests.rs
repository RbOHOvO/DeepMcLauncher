//! 多源下载器的本机 HTTP 模拟服务器测试。

use std::net::SocketAddr;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::{Path as AxumPath, State};
use axum::http::{header, HeaderMap, StatusCode as AxumStatus};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use bytes::Bytes;
use futures_util::stream;
use sha1::Sha1;
use sha2::{Digest, Sha256};
use tokio::fs;
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use super::*;
use crate::events::{TaskProgressBatch, TOPIC_TASK_PROGRESS_BATCH};
use crate::net::mirrors::{BmclapiMirror, MojangOfficialMirror};
use crate::types::{AssetKind, HashSpec, NetworkSettings};

fn sha1_hex(data: &[u8]) -> String {
    let mut h = Sha1::new();
    h.update(data);
    hex::encode(h.finalize())
}

fn sha256_hex(data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    hex::encode(h.finalize())
}

async fn spawn_router(router: Router) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind local mock server");
    let addr = listener.local_addr().expect("local addr");
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    (addr, handle)
}

fn serve_range_bytes(full: &[u8], headers: &HeaderMap) -> Response {
    if let Some(raw_range) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
        if let Some(rest) = raw_range.strip_prefix("bytes=") {
            if let Some(start_str) = rest.strip_suffix('-') {
                if let Ok(start) = start_str.parse::<usize>() {
                    if start < full.len() {
                        let slice = Bytes::copy_from_slice(&full[start..]);
                        return (
                            AxumStatus::PARTIAL_CONTENT,
                            [
                                (
                                    header::CONTENT_RANGE,
                                    format!("bytes {}-{}/{}", start, full.len() - 1, full.len()),
                                ),
                                (header::CONTENT_LENGTH, slice.len().to_string()),
                            ],
                            slice,
                        )
                            .into_response();
                    }
                    return AxumStatus::RANGE_NOT_SATISFIABLE.into_response();
                }
            }
        }
    }

    (
        AxumStatus::OK,
        [(header::CONTENT_LENGTH, full.len().to_string())],
        Bytes::copy_from_slice(full),
    )
        .into_response()
}

#[tokio::test]
async fn concurrent_batch_download_verifies_sha1_sha256_and_polite_user_agent() {
    let payload_a = Arc::new(b"fabric-loader-binary-payload-alpha-1234567890".repeat(64));
    let payload_b = Arc::new(b"minecraft-client-asset-payload-bravo-0987654321".repeat(64));
    let seen_ua_ok = Arc::new(AtomicBool::new(false));

    #[derive(Clone)]
    struct MockState {
        a: Arc<Vec<u8>>,
        b: Arc<Vec<u8>>,
        ua_ok: Arc<AtomicBool>,
    }

    let state = MockState {
        a: Arc::clone(&payload_a),
        b: Arc::clone(&payload_b),
        ua_ok: Arc::clone(&seen_ua_ok),
    };

    let app = Router::new()
        .route(
            "/files/:name",
            get(
                |AxumPath(name): AxumPath<String>,
                 headers: HeaderMap,
                 State(st): State<MockState>| async move {
                    if let Some(ua) = headers
                        .get(header::USER_AGENT)
                        .and_then(|v| v.to_str().ok())
                    {
                        if ua.starts_with("DeepMinecraft/") {
                            st.ua_ok.store(true, Ordering::SeqCst);
                        }
                    }
                    match name.as_str() {
                        "a.jar" => serve_range_bytes(&st.a, &headers),
                        "b.jar" => serve_range_bytes(&st.b, &headers),
                        _ => AxumStatus::NOT_FOUND.into_response(),
                    }
                },
            ),
        )
        .with_state(state);

    let (addr, server_handle) = spawn_router(app).await;
    let base_url = format!("http://{addr}");

    let tmp = tempfile::tempdir().expect("tempdir");
    let dest_a = tmp.path().join("mods/a.jar");
    let dest_b = tmp.path().join("mods/b.jar");

    let registry = Arc::new(MirrorRegistry::empty());
    registry.register(Arc::new(MojangOfficialMirror::default()), true);

    let client = NetClient::new(&NetworkSettings::default(), None).expect("client");
    let downloader = MultiSourceDownloader::with_defaults(client, registry, None);

    let items = vec![
        DownloadItem {
            url: format!("{base_url}/files/a.jar"),
            asset_kind: AssetKind::Library,
            dest_path: dest_a.clone(),
            hash: Some(HashSpec::Sha1(sha1_hex(&payload_a))),
            expected_size: Some(payload_a.len() as u64),
            allow_mirrors: true,
        },
        DownloadItem {
            url: format!("{base_url}/files/b.jar"),
            asset_kind: AssetKind::Asset,
            dest_path: dest_b.clone(),
            hash: Some(HashSpec::Sha256(sha256_hex(&payload_b))),
            expected_size: Some(payload_b.len() as u64),
            allow_mirrors: true,
        },
    ];

    let report = downloader
        .download_batch(
            "task_batch_1",
            "Install Libraries",
            items.clone(),
            CancellationToken::new(),
        )
        .await
        .expect("batch download succeeds");

    assert_eq!(report.completed_files, 2);
    assert_eq!(report.skipped_existing, 0);
    assert_eq!(
        report.total_bytes,
        (payload_a.len() + payload_b.len()) as u64
    );
    assert!(seen_ua_ok.load(Ordering::SeqCst));
    assert_eq!(fs::read(&dest_a).await.unwrap(), *payload_a);
    assert_eq!(fs::read(&dest_b).await.unwrap(), *payload_b);
    assert!(!part_path_for(&dest_a).exists());
    assert!(!part_path_for(&dest_b).exists());

    let second = downloader
        .download_batch(
            "task_batch_2",
            "Verify Existing",
            items,
            CancellationToken::new(),
        )
        .await
        .expect("skip existing");
    assert_eq!(second.completed_files, 2);
    assert_eq!(second.skipped_existing, 2);

    server_handle.abort();
}

#[tokio::test]
async fn mirror_404_500_429_and_corrupt_hash_automatically_fail_over_to_official() {
    let f_404 = Arc::new(b"fresh-release-manifest-not-synced-yet".to_vec());
    let f_500 = Arc::new(b"library-with-mirror-500-glitch".to_vec());
    let f_bad_hash = Arc::new(b"authentic-official-client-bytes".to_vec());
    let f_429 = Arc::new(b"rate-limited-asset-payload".to_vec());

    let bmcl_hits = Arc::new(AtomicUsize::new(0));
    let bmcl_hits_clone = Arc::clone(&bmcl_hits);

    let bmcl_router = Router::new().route(
        "/files/:name",
        get(move |AxumPath(name): AxumPath<String>| {
            let hits = Arc::clone(&bmcl_hits_clone);
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                match name.as_str() {
                    "unsynced.json" => AxumStatus::NOT_FOUND.into_response(),
                    "broken.jar" => AxumStatus::INTERNAL_SERVER_ERROR.into_response(),
                    "tampered.jar" => (
                        AxumStatus::OK,
                        Bytes::from_static(b"corrupted-wrong-bytes!"),
                    )
                        .into_response(),
                    "throttled.bin" => AxumStatus::TOO_MANY_REQUESTS.into_response(),
                    _ => AxumStatus::NOT_FOUND.into_response(),
                }
            }
        }),
    );

    #[derive(Clone)]
    struct OfficialData {
        f_404: Arc<Vec<u8>>,
        f_500: Arc<Vec<u8>>,
        f_bad_hash: Arc<Vec<u8>>,
        f_429: Arc<Vec<u8>>,
    }

    let official_state = OfficialData {
        f_404: Arc::clone(&f_404),
        f_500: Arc::clone(&f_500),
        f_bad_hash: Arc::clone(&f_bad_hash),
        f_429: Arc::clone(&f_429),
    };

    let official_router = Router::new()
        .route(
            "/files/:name",
            get(
                |AxumPath(name): AxumPath<String>,
                 headers: HeaderMap,
                 State(st): State<OfficialData>| async move {
                    match name.as_str() {
                        "unsynced.json" => serve_range_bytes(&st.f_404, &headers),
                        "broken.jar" => serve_range_bytes(&st.f_500, &headers),
                        "tampered.jar" => serve_range_bytes(&st.f_bad_hash, &headers),
                        "throttled.bin" => serve_range_bytes(&st.f_429, &headers),
                        _ => AxumStatus::NOT_FOUND.into_response(),
                    }
                },
            ),
        )
        .with_state(official_state);

    let (bmcl_addr, bmcl_srv) = spawn_router(bmcl_router).await;
    let (off_addr, off_srv) = spawn_router(official_router).await;

    let off_base = format!("http://{off_addr}");
    let bmcl_base = format!("http://{bmcl_addr}");

    let registry = Arc::new(MirrorRegistry::empty());
    registry.register(
        Arc::new(
            BmclapiMirror::new(100, 8)
                .with_base_url(&bmcl_base)
                .with_custom_rewrite(&off_base, &bmcl_base),
        ),
        true,
    );
    registry.register(Arc::new(MojangOfficialMirror::new(10, 8)), true);

    let cfg = DownloaderConfig {
        max_rate_limit_retries: 1,
        rate_limit_base_backoff: Duration::from_millis(15),
        ..DownloaderConfig::default()
    };
    let downloader = MultiSourceDownloader::new(NetClient::default(), registry, None, cfg);

    let tmp = tempfile::tempdir().expect("tempdir");
    let make_item = |name: &str, data: &[u8]| DownloadItem {
        url: format!("{off_base}/files/{name}"),
        asset_kind: AssetKind::Library,
        dest_path: tmp.path().join(name),
        hash: Some(HashSpec::Sha256(sha256_hex(data))),
        expected_size: None,
        allow_mirrors: true,
    };

    let items = vec![
        make_item("unsynced.json", &f_404),
        make_item("broken.jar", &f_500),
        make_item("tampered.jar", &f_bad_hash),
        make_item("throttled.bin", &f_429),
    ];

    let report = downloader
        .download_batch(
            "task_failover",
            "Failover Test",
            items,
            CancellationToken::new(),
        )
        .await
        .expect("all 4 items fail over cleanly to official source");

    assert_eq!(report.completed_files, 4);
    assert_eq!(report.fallback_to_official_count, 4);
    assert_eq!(bmcl_hits.load(Ordering::SeqCst), 5);
    assert_eq!(
        fs::read(tmp.path().join("tampered.jar")).await.unwrap(),
        *f_bad_hash
    );

    bmcl_srv.abort();
    off_srv.abort();
}

#[tokio::test]
async fn part_file_resumes_with_http_206_partial_content() {
    let full_data: Arc<Vec<u8>> = Arc::new((0_u32..10_000).flat_map(|n| n.to_le_bytes()).collect());
    let split_offset = 16_000_usize;

    let saw_206_range = Arc::new(AtomicBool::new(false));
    let saw_206_clone = Arc::clone(&saw_206_range);
    let data_clone = Arc::clone(&full_data);

    let router = Router::new().route(
        "/resume.bin",
        get(move |headers: HeaderMap| {
            let data = Arc::clone(&data_clone);
            let flag = Arc::clone(&saw_206_clone);
            async move {
                if let Some(r) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
                    if r == format!("bytes={split_offset}-") {
                        flag.store(true, Ordering::SeqCst);
                    }
                }
                serve_range_bytes(&data, &headers)
            }
        }),
    );

    let (addr, srv) = spawn_router(router).await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let dest = tmp.path().join("resume.bin");
    let part = part_path_for(&dest);

    fs::create_dir(part.parent().unwrap()).await.unwrap();
    fs::write(&part, &full_data[..split_offset])
        .await
        .expect("write initial .part");

    let registry = Arc::new(MirrorRegistry::empty());
    registry.register(Arc::new(MojangOfficialMirror::default()), true);
    let downloader = MultiSourceDownloader::with_defaults(NetClient::default(), registry, None);

    let item = DownloadItem {
        url: format!("http://{addr}/resume.bin"),
        asset_kind: AssetKind::ClientJar,
        dest_path: dest.clone(),
        hash: Some(HashSpec::Sha256(sha256_hex(&full_data))),
        expected_size: Some(full_data.len() as u64),
        allow_mirrors: true,
    };

    let report = downloader
        .download_one("task_resume", item, CancellationToken::new())
        .await
        .expect("resume succeeds");

    assert!(saw_206_range.load(Ordering::SeqCst));
    assert_eq!(report.completed_files, 1);
    assert_eq!(report.total_bytes, full_data.len() as u64);
    assert!(!part.exists());
    assert_eq!(fs::read(&dest).await.unwrap(), *full_data);

    srv.abort();
}

#[tokio::test]
async fn hot_disabling_bmclapi_mid_download_switches_to_official_without_dropping_task() {
    check_hot_disable(false).await;
}

#[tokio::test]
async fn hot_disabling_explicit_pack_url_cancels_the_stream_and_resumes_on_official_url() {
    check_hot_disable(true).await;
}

async fn check_hot_disable(explicit_pack_urls: bool) {
    let chunk_size = 8 * 1024;
    let total_chunks = 8;
    let full_data: Arc<Vec<u8>> = Arc::new(
        (0..(chunk_size * total_chunks))
            .map(|i| ((i * 31 + 7) % 251) as u8)
            .collect(),
    );

    let (entered_bmcl_tx, entered_bmcl_rx) = tokio::sync::oneshot::channel::<()>();
    let entered_bmcl_tx = Arc::new(Mutex::new(Some(entered_bmcl_tx)));
    let bmcl_data = Arc::clone(&full_data);

    let bmcl_router = Router::new().route(
        "/stream.jar",
        get(move |_headers: HeaderMap| {
            let data = Arc::clone(&bmcl_data);
            let notify = Arc::clone(&entered_bmcl_tx);
            async move {
                let body_stream = async_stream_chunks(data, chunk_size, notify);
                Response::builder()
                    .status(AxumStatus::OK)
                    .body(Body::from_stream(body_stream))
                    .unwrap()
            }
        }),
    );

    let official_range_hit = Arc::new(AtomicBool::new(false));
    let official_range_clone = Arc::clone(&official_range_hit);
    let official_data = Arc::clone(&full_data);

    let official_router = Router::new().route(
        "/stream.jar",
        get(move |headers: HeaderMap| {
            let data = Arc::clone(&official_data);
            let range_flag = Arc::clone(&official_range_clone);
            async move {
                if headers.contains_key(header::RANGE) {
                    range_flag.store(true, Ordering::SeqCst);
                }
                serve_range_bytes(&data, &headers)
            }
        }),
    );

    let (bmcl_addr, bmcl_srv) = spawn_router(bmcl_router).await;
    let (off_addr, off_srv) = spawn_router(official_router).await;
    let off_base = format!("http://{off_addr}");
    let bmcl_base = format!("http://{bmcl_addr}");

    let registry = Arc::new(MirrorRegistry::empty());
    registry.register(
        Arc::new(
            BmclapiMirror::new(100, 4)
                .with_base_url(&bmcl_base)
                .with_custom_rewrite(&off_base, &bmcl_base),
        ),
        true,
    );
    registry.register(Arc::new(MojangOfficialMirror::new(10, 4)), true);

    let downloader =
        MultiSourceDownloader::with_defaults(NetClient::default(), Arc::clone(&registry), None);

    let tmp = tempfile::tempdir().expect("tempdir");
    let dest = tmp.path().join("stream.jar");
    let official_url = format!("{off_base}/stream.jar");
    let item = DownloadItem {
        url: if explicit_pack_urls {
            format!("{bmcl_base}/stream.jar")
        } else {
            official_url.clone()
        },
        asset_kind: AssetKind::Mod,
        dest_path: dest.clone(),
        hash: Some(HashSpec::Sha256(sha256_hex(&full_data))),
        expected_size: Some(full_data.len() as u64),
        allow_mirrors: !explicit_pack_urls,
    };
    let plan = DownloadPlan {
        item,
        fallback_urls: if explicit_pack_urls {
            vec![official_url]
        } else {
            Vec::new()
        },
        sha512: explicit_pack_urls.then(|| hex::encode(sha2::Sha512::digest(&full_data[..]))),
    };

    let dl_clone = downloader.clone();
    let dl_task = tokio::spawn(async move {
        dl_clone
            .download_plans(
                "task_hot_switch".into(),
                "mod.jar".into(),
                None,
                None,
                vec![plan],
                CancellationToken::new(),
            )
            .await
    });

    entered_bmcl_rx.await.expect("BMCLAPI stream started");
    wait_for_part_bytes(&dest, chunk_size as u64).await;
    assert!(downloader.set_mirror_enabled("bmclapi", false));

    let report = dl_task
        .await
        .expect("join download task")
        .expect("download seamlessly switches to official and completes");

    assert_eq!(report.completed_files, 1);
    assert_eq!(report.fallback_to_official_count, 1);
    assert!(official_range_hit.load(Ordering::SeqCst));
    assert_eq!(fs::read(&dest).await.unwrap(), *full_data);

    bmcl_srv.abort();
    off_srv.abort();
}

#[tokio::test]
async fn disabling_all_mirrors_pauses_with_part_preserved_and_reenabling_resumes() {
    let chunk_size = 8 * 1024;
    let full_data: Arc<Vec<u8>> = Arc::new(vec![0x5A_u8; chunk_size * 6]);

    let (started_tx, started_rx) = tokio::sync::oneshot::channel::<()>();
    let started_tx = Arc::new(Mutex::new(Some(started_tx)));
    let srv_data = Arc::clone(&full_data);

    let router = Router::new().route(
        "/pack.zip",
        get(move |headers: HeaderMap| {
            let data = Arc::clone(&srv_data);
            let notify = Arc::clone(&started_tx);
            async move {
                if headers.contains_key(header::RANGE) {
                    return serve_range_bytes(&data, &headers);
                }
                let body_stream = async_stream_chunks(data, chunk_size, notify);
                Response::builder()
                    .status(AxumStatus::OK)
                    .body(Body::from_stream(body_stream))
                    .unwrap()
            }
        }),
    );

    let (addr, srv) = spawn_router(router).await;
    let registry = Arc::new(MirrorRegistry::empty());
    registry.register(Arc::new(MojangOfficialMirror::default()), true);

    let bus = EventBus::default();
    let downloader = MultiSourceDownloader::with_defaults(
        NetClient::default(),
        Arc::clone(&registry),
        Some(bus),
    );

    let tmp = tempfile::tempdir().expect("tempdir");
    let dest = tmp.path().join("pack.zip");
    let part = part_path_for(&dest);
    let item = DownloadItem {
        url: format!("http://{addr}/pack.zip"),
        asset_kind: AssetKind::Mod,
        dest_path: dest.clone(),
        hash: Some(HashSpec::Sha256(sha256_hex(&full_data))),
        expected_size: Some(full_data.len() as u64),
        allow_mirrors: true,
    };

    let dl_clone = downloader.clone();
    let item_clone = item.clone();
    let first_run = tokio::spawn(async move {
        dl_clone
            .download_one("task_pause_zero", item_clone, CancellationToken::new())
            .await
    });

    started_rx.await.expect("initial chunks written");
    wait_for_part_bytes(&dest, (chunk_size * 2) as u64).await;
    assert!(downloader.set_mirror_enabled("mojang", false));

    let err = first_run
        .await
        .expect("join")
        .expect_err("must pause with PausedNoMirror");
    assert_eq!(err.code, ErrorCode::PausedNoMirror);
    assert!(!dest.exists());
    let saved_part_len = fs::metadata(&part)
        .await
        .expect(".part file must be preserved")
        .len();
    assert!(saved_part_len >= (chunk_size * 2) as u64);
    assert!(saved_part_len < full_data.len() as u64);

    assert!(downloader.set_mirror_enabled("mojang", true));
    let report = downloader
        .download_one("task_resume_after_pause", item, CancellationToken::new())
        .await
        .expect("resumes cleanly after re-enabling mirror");

    assert_eq!(report.completed_files, 1);
    assert!(!part.exists());
    assert_eq!(fs::read(&dest).await.unwrap(), *full_data);

    srv.abort();
}

#[tokio::test]
async fn progress_events_are_throttled_at_100ms_intervals_without_chunk_flooding() {
    let payload = Arc::new(vec![0xAB_u8; 25 * 1024]);
    let payload_srv = Arc::clone(&payload);

    let router = Router::new().route(
        "/paced.jar",
        get(move || {
            let data = Arc::clone(&payload_srv);
            async move {
                let stream = stream::unfold(0_usize, move |idx| {
                    let data = Arc::clone(&data);
                    async move {
                        if idx >= 25 {
                            return None;
                        }
                        tokio::time::sleep(Duration::from_millis(12)).await;
                        let start = idx * 1024;
                        let slice = Bytes::copy_from_slice(&data[start..start + 1024]);
                        Some((Ok::<Bytes, std::io::Error>(slice), idx + 1))
                    }
                });
                Response::builder()
                    .status(AxumStatus::OK)
                    .body(Body::from_stream(stream))
                    .unwrap()
            }
        }),
    );

    let (addr, srv) = spawn_router(router).await;
    let bus = EventBus::default();
    let mut rx = bus.subscribe();

    let registry = Arc::new(MirrorRegistry::empty());
    registry.register(Arc::new(MojangOfficialMirror::default()), true);
    let downloader =
        MultiSourceDownloader::with_defaults(NetClient::default(), registry, Some(bus));

    let tmp = tempfile::tempdir().expect("tempdir");
    let item = DownloadItem {
        url: format!("http://{addr}/paced.jar"),
        asset_kind: AssetKind::ClientJar,
        dest_path: tmp.path().join("paced.jar"),
        hash: Some(HashSpec::Sha1(sha1_hex(&payload))),
        expected_size: Some(payload.len() as u64),
        allow_mirrors: true,
    };

    let report = downloader
        .download_batch(
            "task_progress_throttle",
            "Download Client",
            vec![item],
            CancellationToken::new(),
        )
        .await
        .expect("paced download succeeds");
    assert_eq!(report.completed_files, 1);

    let mut received_batches: Vec<TaskProgressBatch> = Vec::new();
    while let Ok(env) = rx.try_recv() {
        if env.topic == TOPIC_TASK_PROGRESS_BATCH {
            let parsed: TaskProgressBatch =
                serde_json::from_value(env.payload.clone()).expect("valid TaskProgressBatch");
            received_batches.push(parsed);
        }
    }

    assert!(
        received_batches
            .iter()
            .any(|b| b.tasks[0].status == "running"),
        "expected at least one 100ms periodic running progress batch, got: {received_batches:?}"
    );
    assert_eq!(
        received_batches.last().unwrap().tasks[0].status,
        "completed"
    );
    assert!(
        received_batches.len() <= 8,
        "expected 100ms throttled batches (<=8), got {}",
        received_batches.len()
    );

    srv.abort();
}

#[tokio::test]
async fn bogus_206_content_range_never_corrupts_part_and_fails_over_to_official() {
    let full_data: Arc<Vec<u8>> = Arc::new((0_u32..4_000).flat_map(|n| n.to_le_bytes()).collect());
    let resume_at = 4_000_usize;
    let bmcl_data = Arc::clone(&full_data);

    // Buggy mirror returns HTTP 206 starting at byte 0 instead of requested `resume_at`.
    let bmcl_router = Router::new().route(
        "/range_bug.bin",
        get(move || {
            let data = Arc::clone(&bmcl_data);
            async move {
                (
                    AxumStatus::PARTIAL_CONTENT,
                    [
                        (
                            header::CONTENT_RANGE,
                            format!("bytes 0-{}/{}", data.len() - 1, data.len()),
                        ),
                        (header::CONTENT_LENGTH, data.len().to_string()),
                    ],
                    Bytes::copy_from_slice(&data),
                )
                    .into_response()
            }
        }),
    );

    let off_data = Arc::clone(&full_data);
    let official_router = Router::new().route(
        "/range_bug.bin",
        get(move |headers: HeaderMap| {
            let data = Arc::clone(&off_data);
            async move { serve_range_bytes(&data, &headers) }
        }),
    );

    let (bmcl_addr, bmcl_srv) = spawn_router(bmcl_router).await;
    let (off_addr, off_srv) = spawn_router(official_router).await;
    let off_base = format!("http://{off_addr}");
    let bmcl_base = format!("http://{bmcl_addr}");

    let registry = Arc::new(MirrorRegistry::empty());
    registry.register(
        Arc::new(
            BmclapiMirror::new(100, 4)
                .with_base_url(&bmcl_base)
                .with_custom_rewrite(&off_base, &bmcl_base),
        ),
        true,
    );
    registry.register(Arc::new(MojangOfficialMirror::new(10, 4)), true);

    let downloader = MultiSourceDownloader::with_defaults(NetClient::default(), registry, None);
    let tmp = tempfile::tempdir().expect("tempdir");
    let dest = tmp.path().join("range_bug.bin");
    let part = part_path_for(&dest);
    fs::create_dir(part.parent().unwrap()).await.unwrap();
    fs::write(&part, &full_data[..resume_at])
        .await
        .expect("seed .part");

    let item = DownloadItem {
        url: format!("{off_base}/range_bug.bin"),
        asset_kind: AssetKind::ClientJar,
        dest_path: dest.clone(),
        hash: Some(HashSpec::Sha256(sha256_hex(&full_data))),
        expected_size: Some(full_data.len() as u64),
        allow_mirrors: true,
    };

    let report = downloader
        .download_one("task_206_guard", item, CancellationToken::new())
        .await
        .expect("fails over cleanly to official without corrupting .part");
    assert_eq!(report.completed_files, 1);
    assert_eq!(report.fallback_to_official_count, 1);
    assert_eq!(fs::read(&dest).await.unwrap(), *full_data);

    bmcl_srv.abort();
    off_srv.abort();
}

#[tokio::test]
async fn allow_mirrors_false_never_uses_bmclapi_even_when_official_fails() {
    let bmcl_hits = Arc::new(AtomicUsize::new(0));
    let bmcl_hits_srv = Arc::clone(&bmcl_hits);

    let bmcl_router = Router::new().route(
        "/direct.jar",
        get(move || {
            let hits = Arc::clone(&bmcl_hits_srv);
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                (AxumStatus::OK, Bytes::from_static(b"wrong-mirror-payload")).into_response()
            }
        }),
    );
    let official_router = Router::new().route(
        "/direct.jar",
        get(|| async { AxumStatus::SERVICE_UNAVAILABLE.into_response() }),
    );

    let (bmcl_addr, bmcl_srv) = spawn_router(bmcl_router).await;
    let (off_addr, off_srv) = spawn_router(official_router).await;
    let off_base = format!("http://{off_addr}");
    let bmcl_base = format!("http://{bmcl_addr}");

    let registry = Arc::new(MirrorRegistry::empty());
    registry.register(
        Arc::new(
            BmclapiMirror::new(100, 4)
                .with_base_url(&bmcl_base)
                .with_custom_rewrite(&off_base, &bmcl_base),
        ),
        true,
    );
    registry.register(Arc::new(MojangOfficialMirror::new(10, 4)), true);

    let downloader = MultiSourceDownloader::with_defaults(NetClient::default(), registry, None);
    let tmp = tempfile::tempdir().expect("tempdir");
    let item = DownloadItem {
        url: format!("{off_base}/direct.jar"),
        asset_kind: AssetKind::Mod,
        dest_path: tmp.path().join("direct.jar"),
        hash: None,
        expected_size: None,
        allow_mirrors: false,
    };

    let err = downloader
        .download_one("task_no_mirror_borrow", item, CancellationToken::new())
        .await
        .expect_err("must fail when official returns 503 with allow_mirrors = false");
    assert_eq!(err.code, ErrorCode::NetworkError);
    assert_eq!(
        bmcl_hits.load(Ordering::SeqCst),
        0,
        "allow_mirrors=false must never touch non-official mirror"
    );

    bmcl_srv.abort();
    off_srv.abort();
}

#[tokio::test]
async fn download_one_with_call_id_uses_canonical_label_and_unique_task_ids() {
    let payload = b"mod-jar-bytes".to_vec();
    let app = Router::new().route(
        "/mod.jar",
        get({
            let body = payload.clone();
            move || {
                let body = body.clone();
                async move { body }
            }
        }),
    );
    let (addr, srv) = spawn_router(app).await;
    let registry = Arc::new(MirrorRegistry::empty());
    registry.register(Arc::new(MojangOfficialMirror::new(10, 4)), true);
    let bus = EventBus::default();
    let mut rx = bus.subscribe();
    let downloader =
        MultiSourceDownloader::with_defaults(NetClient::default(), registry, Some(bus));

    let tmp = tempfile::tempdir().expect("tempdir");
    for (idx, cid) in [(1_u8, "call-mod-1"), (2_u8, "call-mod-2")] {
        let item = DownloadItem {
            url: format!("http://{addr}/mod.jar"),
            asset_kind: AssetKind::Mod,
            dest_path: tmp.path().join(format!("mod_01TEMP{idx}.jar")),
            hash: None,
            expected_size: Some(payload.len() as u64),
            allow_mirrors: false,
        };
        downloader
            .download_one_with_call_id(
                "mod.install",
                Some(cid.to_string()),
                item,
                CancellationToken::new(),
            )
            .await
            .expect("download_one_with_call_id");
    }

    let mut seen_ids = std::collections::BTreeSet::new();
    let mut seen_calls = std::collections::BTreeSet::new();
    while let Ok(Ok(env)) = tokio::time::timeout(Duration::from_millis(50), rx.recv()).await {
        if env.topic == TOPIC_TASK_PROGRESS_BATCH {
            let batch: TaskProgressBatch = serde_json::from_value(env.payload.clone()).unwrap();
            for t in batch.tasks {
                assert_eq!(t.label, "mod.install", "must never expose temp filename");
                seen_ids.insert(t.task_id);
                if let Some(c) = t.call_id {
                    seen_calls.insert(c);
                }
            }
        }
    }
    assert_eq!(
        seen_ids.len(),
        2,
        "concurrent mod.install tasks must have distinct task_ids"
    );
    assert!(seen_calls.contains("call-mod-1") && seen_calls.contains("call-mod-2"));
    srv.abort();
}

async fn wait_for_part_bytes(destination: &Path, min_bytes: u64) {
    let checkpoint = part_path_for(destination);
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        let Ok(mut entries) = fs::read_dir(checkpoint.parent().unwrap()).await else {
            tokio::time::sleep(Duration::from_millis(5)).await;
            continue;
        };
        while let Some(entry) = entries.next_entry().await.unwrap() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.ends_with(".part")
                && entry
                    .metadata()
                    .await
                    .is_ok_and(|meta| meta.len() >= min_bytes)
            {
                return;
            }
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!(
        "timed out waiting for {} to reach {} bytes",
        destination.display(),
        min_bytes
    );
}

fn async_stream_chunks(
    data: Arc<Vec<u8>>,
    chunk_size: usize,
    started_notify: Arc<Mutex<Option<tokio::sync::oneshot::Sender<()>>>>,
) -> impl futures_util::Stream<Item = Result<Bytes, std::io::Error>> + Send {
    stream::unfold(0_usize, move |idx| {
        let data = Arc::clone(&data);
        let notify = Arc::clone(&started_notify);
        async move {
            let start = idx * chunk_size;
            if start >= data.len() {
                return None;
            }
            if idx == 2 {
                if let Some(tx) = notify.lock().await.take() {
                    let _ = tx.send(());
                }
                tokio::time::sleep(Duration::from_secs(5)).await;
            } else if idx > 2 {
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            let end = (start + chunk_size).min(data.len());
            Some((
                Ok::<Bytes, std::io::Error>(Bytes::copy_from_slice(&data[start..end])),
                idx + 1,
            ))
        }
    })
}

#[tokio::test]
async fn pack_redirect_to_disabled_provider_advances_without_opening_mirror_connection() {
    let hits = Arc::new(AtomicUsize::new(0));
    let mirror_hits = Arc::clone(&hits);
    let mirror = Router::new().route(
        "/mod.jar",
        get(move || {
            mirror_hits.fetch_add(1, Ordering::Relaxed);
            async { "same bytes" }
        }),
    );
    let (bmcl_addr, mirror_server) = spawn_router(mirror).await;
    let bmcl = format!("http://{bmcl_addr}");
    let location = format!("{bmcl}/mod.jar");
    let official = Router::new()
        .route(
            "/redirect",
            get(move || {
                let location = location.clone();
                async move { (AxumStatus::FOUND, [(header::LOCATION, location)]) }
            }),
        )
        .route("/fallback", get(|| async { "same bytes" }));
    let (official_addr, official_server) = spawn_router(official).await;
    let registry = Arc::new(MirrorRegistry::empty());
    registry.register(
        Arc::new(BmclapiMirror::default().with_base_url(bmcl)),
        false,
    );
    registry.register(Arc::new(MojangOfficialMirror::default()), true);
    let downloader = MultiSourceDownloader::with_defaults(NetClient::default(), registry, None);
    let temp = tempfile::tempdir().unwrap();
    for (i, enabled) in [false, true].into_iter().enumerate() {
        downloader.set_mirror_enabled("bmclapi", enabled);
        let dest = temp.path().join(format!("{i}.jar"));
        let plan = DownloadPlan {
            item: DownloadItem {
                url: format!("http://{official_addr}/redirect"),
                dest_path: dest.clone(),
                asset_kind: AssetKind::Mod,
                hash: None,
                expected_size: Some(10),
                allow_mirrors: false,
            },
            fallback_urls: vec![format!("http://{official_addr}/fallback")],
            sha512: Some(hex::encode(sha2::Sha512::digest(b"same bytes"))),
        };
        downloader
            .download_plans(
                "pack".into(),
                "pack".into(),
                None,
                None,
                vec![plan],
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(fs::read(&dest).await.unwrap(), b"same bytes");
        assert_eq!(hits.load(Ordering::Relaxed), i);
    }
    mirror_server.abort();
    official_server.abort();
}

#[tokio::test]
async fn bad_resumed_digest_retries_once_without_range_on_same_mirror() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = requests.clone();
    let router = Router::new().route(
        "/file",
        get(move |headers: HeaderMap| {
            let seen = seen.clone();
            async move {
                seen.lock().await.push(headers.get(header::RANGE).cloned());
                serve_range_bytes(b"fresh-file", &headers)
            }
        }),
    );
    let (addr, server) = spawn_router(router).await;
    let tmp = tempfile::tempdir().unwrap();
    let dest = tmp.path().join("file.jar");
    let part = part_path_for(&dest);
    fs::create_dir(part.parent().unwrap()).await.unwrap();
    fs::write(&part, b"bad").await.unwrap();
    let registry = Arc::new(MirrorRegistry::empty());
    registry.register(Arc::new(MojangOfficialMirror::default()), true);
    let downloader = MultiSourceDownloader::with_defaults(NetClient::default(), registry, None);
    let item = DownloadItem {
        url: format!("http://{addr}/file"),
        asset_kind: AssetKind::Library,
        dest_path: dest.clone(),
        hash: Some(HashSpec::Sha256(sha256_hex(b"fresh-file"))),
        expected_size: Some(10),
        allow_mirrors: true,
    };
    downloader
        .download_one("recover", item, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(
        *requests.lock().await,
        [Some("bytes=3-".parse().unwrap()), None]
    );
    assert_eq!(fs::read(dest).await.unwrap(), b"fresh-file");
    assert!(!part.exists());
    server.abort();
}

#[tokio::test]
async fn resizing_gate_keeps_outstanding_permits_charged() {
    use futures_util::FutureExt;
    let gate = super::gate::TransferGate::new(2);
    let first = gate.acquire().await;
    let second = gate.acquire().await;
    gate.set_limit(2);
    assert!(gate.acquire().now_or_never().is_none());
    gate.set_limit(1);
    drop(second);
    assert!(gate.acquire().now_or_never().is_none());
    gate.set_limit(3);
    let third = gate.acquire().await;
    let fourth = gate.acquire().await;
    assert!(gate.acquire().now_or_never().is_none());
    drop((first, third, fourth));
}

#[tokio::test]
async fn dropping_a_blocked_download_stops_progress_broadcast() {
    let tmp = tempfile::tempdir().unwrap();
    let dest = tmp.path().join("blocked.jar");
    let target = staging::bind_destination(&dest).await.unwrap();
    let cancel = CancellationToken::new();
    let _held = staging::lock_destination(&target, &cancel, &cancel)
        .await
        .unwrap();
    let bus = EventBus::new(16);
    let mut events = bus.subscribe();
    let downloader = MultiSourceDownloader::new(
        NetClient::default(),
        Arc::new(MirrorRegistry::empty()),
        Some(bus),
        DownloaderConfig {
            progress_interval: Duration::from_millis(10),
            ..Default::default()
        },
    );
    let item = DownloadItem {
        url: "https://example.org/file".into(),
        asset_kind: AssetKind::Library,
        dest_path: dest,
        hash: None,
        expected_size: None,
        allow_mirrors: true,
    };
    let task = tokio::spawn(async move { downloader.download_one("blocked", item, cancel).await });
    tokio::time::timeout(Duration::from_secs(2), events.recv())
        .await
        .unwrap()
        .unwrap();
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    while events.try_recv().is_ok() {}
    // The ticker either releases its last sender or stops sending frames.
    assert!(!matches!(
        tokio::time::timeout(Duration::from_millis(80), events.recv()).await,
        Ok(Ok(_))
    ));
}
