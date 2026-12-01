//! 不依赖网络的下载合并、暂存隔离和诊断脱敏测试。

use std::sync::Arc;
use std::time::Duration;

use sha2::{Digest, Sha256};
use tokio::fs;
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;

use super::staging::{bind_destination, lock_destination, StagedDownload};
use super::{part_path_for, MultiSourceDownloader};
use crate::net::{redact_url_for_diagnostics, BmclapiMirror, MirrorRegistry, NetClient};
use crate::types::{AssetKind, DownloadItem, HashSpec};
use crate::ErrorCode;

fn item(path: std::path::PathBuf, payload: &[u8]) -> DownloadItem {
    DownloadItem {
        url: "https://user:pass@cdn.example.com/files/mod.jar?token=TOPSECRET&sig=XYZ#frag".into(),
        dest_path: path,
        hash: Some(HashSpec::Sha256(hex::encode(Sha256::digest(payload)))),
        expected_size: Some(payload.len() as u64),
        asset_kind: AssetKind::Library,
        allow_mirrors: false,
    }
}

#[tokio::test]
async fn same_canonical_destination_waits_and_rechecks_verified_output() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file.jar");
    let alias = dir.path().join(".").join("file.jar");
    let target = bind_destination(&path).await.unwrap();
    let equivalent = bind_destination(&alias).await.unwrap();
    let cancel = CancellationToken::new();
    let guard = lock_destination(&target, &cancel, &cancel).await.unwrap();
    {
        let second = lock_destination(&equivalent, &cancel, &cancel);
        tokio::pin!(second);
        assert!(futures_util::poll!(&mut second).is_pending());
    }

    let payload = b"verified pool jar";
    let mut staged = StagedDownload::begin(target.clone(), Some(payload.len() as u64))
        .await
        .unwrap();
    let downloader = MultiSourceDownloader::with_defaults(
        NetClient::default(),
        Arc::new(MirrorRegistry::empty()),
        None,
    );
    let waiting = downloader.download_one("second", item(alias, payload), cancel.clone());
    tokio::pin!(waiting);
    assert!(
        tokio::time::timeout(Duration::from_millis(20), &mut waiting)
            .await
            .is_err()
    );

    staged.file.write_all(payload).await.unwrap();
    staged.file.flush().await.unwrap();
    staged.finish(Some(target), false).await.unwrap();
    drop(guard);
    // 已无可用镜像，只能在锁内复用刚发布的成品。
    let report = waiting.await.unwrap();
    assert_eq!(report.skipped_existing, 1);
    assert_eq!(fs::read(path).await.unwrap(), payload);
}

#[tokio::test]
async fn staging_files_are_unique_and_resume_checkpoint_is_preserved() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file.jar");
    let checkpoint = part_path_for(&path);
    fs::create_dir(checkpoint.parent().unwrap()).await.unwrap();
    fs::write(&checkpoint, b"prefix").await.unwrap();
    let target = bind_destination(&path).await.unwrap();
    let (first, second) = tokio::try_join!(
        StagedDownload::begin(target.clone(), Some(12)),
        StagedDownload::begin(target, Some(12)),
    )
    .unwrap();
    let stage = checkpoint.parent().unwrap();
    let names: Vec<_> = std::fs::read_dir(stage)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.as_str() != checkpoint.file_name().unwrap())
        .collect();
    assert_eq!(names.len(), 2);
    assert_ne!(names[0], names[1]);
    assert!(names.iter().all(|name| {
        name.strip_suffix(".part")
            .is_some_and(|id| ulid::Ulid::from_string(id).is_ok())
    }));
    first.finish(None, true).await.unwrap();
    second.finish(None, false).await.unwrap();
    assert_eq!(fs::read(&checkpoint).await.unwrap(), b"prefix");
    assert_eq!(std::fs::read_dir(stage).unwrap().count(), 1);
}

#[cfg(unix)]
#[tokio::test]
async fn downloader_rejects_symlink_parents_and_checkpoints() {
    use std::os::unix::fs::symlink;

    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    symlink(outside.path(), dir.path().join("link")).unwrap();
    assert!(matches!(
        bind_destination(&dir.path().join("link/subdir/file.jar")).await,
        Err(error) if error.code == ErrorCode::SandboxViolation
    ));
    assert!(!outside.path().join("subdir").exists());

    // Red-team `#140`: even if `outside/cache` (or `pool` / `.dmc`) exists as a real directory,
    // an intermediate symlink `link -> outside` MUST still be rejected with `SandboxViolation`!
    fs::create_dir_all(outside.path().join("cache"))
        .await
        .unwrap();
    assert!(matches!(
        bind_destination(&dir.path().join("link/cache/file.jar")).await,
        Err(error) if error.code == ErrorCode::SandboxViolation
    ));
    assert!(!outside.path().join("cache/file.jar").exists());

    let secret = outside.path().join("secret");
    fs::write(&secret, b"unchanged").await.unwrap();
    let target = bind_destination(&dir.path().join("file.jar"))
        .await
        .unwrap();
    let checkpoint = part_path_for(&target.path());
    fs::create_dir(checkpoint.parent().unwrap()).await.unwrap();
    symlink(&secret, checkpoint).unwrap();
    assert!(matches!(
        StagedDownload::begin(target, None).await,
        Err(error) if error.code == ErrorCode::SandboxViolation
    ));
    assert_eq!(fs::read(secret).await.unwrap(), b"unchanged");
}

#[tokio::test]
async fn signed_download_url_is_redacted_in_failing_download_diagnostics() {
    let dir = tempfile::tempdir().unwrap();
    let item = item(dir.path().join("file.jar"), b"payload");
    let safe = redact_url_for_diagnostics(&item.url);
    let mirrors = Arc::new(MirrorRegistry::empty());
    mirrors.register(Arc::new(BmclapiMirror::new(100, 1)), true);
    let downloader = MultiSourceDownloader::with_defaults(NetClient::default(), mirrors, None);
    let error = downloader
        .download_one("test", item, CancellationToken::new())
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::NetworkError);
    for diagnostic in [&safe, &error.message] {
        assert!(diagnostic.contains("cdn.example.com/files/mod.jar"));
        for secret in [
            "TOPSECRET",
            "XYZ",
            "pass",
            "frag",
            "?token",
            "sig=",
            "user:",
        ] {
            assert!(!diagnostic.contains(secret), "{diagnostic}");
        }
    }
}

#[tokio::test]
async fn download_checkpoint_cannot_collide_with_part_named_destination() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("foo");
    let part_named_dest = dir.path().join("foo.part");
    fs::write(&part_named_dest, b"existing output")
        .await
        .unwrap();

    let checkpoint = part_path_for(&dest);
    fs::create_dir(checkpoint.parent().unwrap()).await.unwrap();
    let payload = b"verified cache that needs publication";
    fs::write(&checkpoint, payload).await.unwrap();
    let downloader = MultiSourceDownloader::with_defaults(
        NetClient::default(),
        Arc::new(MirrorRegistry::empty()),
        None,
    );
    downloader
        .download_one(
            "publish",
            item(dest.clone(), payload),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(fs::read(&dest).await.unwrap(), payload);
    assert_eq!(fs::read(part_named_dest).await.unwrap(), b"existing output");
    assert!(!checkpoint.exists());
}

#[tokio::test]
async fn staging_publish_rejects_replaced_verified_file_identity() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("foo");
    let dest = bind_destination(&dest).await.unwrap();
    let mut staged = StagedDownload::begin(dest.clone(), None).await.unwrap();
    staged.file.write_all(b"verified").await.unwrap();
    staged.file.flush().await.unwrap();
    let checkpoint = part_path_for(&dest.path());
    let path = fs::read_dir(checkpoint.parent().unwrap())
        .await
        .unwrap()
        .next_entry()
        .await
        .unwrap()
        .unwrap()
        .path();
    fs::rename(&path, path.with_extension("previous"))
        .await
        .unwrap();
    fs::write(path, b"impostor").await.unwrap();
    let error = staged.finish(Some(dest.clone()), false).await.unwrap_err();
    assert_eq!(error.code, ErrorCode::Conflict);
    assert!(!dest.path().exists());
}

#[cfg(unix)]
#[tokio::test]
async fn publishing_refuses_substituted_stage_inode() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file.jar");
    let target = bind_destination(&path).await.unwrap();
    let mut staged = StagedDownload::begin(Arc::clone(&target), None)
        .await
        .unwrap();
    staged.file.write_all(b"validated data").await.unwrap();
    staged.file.sync_all().await.unwrap();
    let staging = part_path_for(&path);
    let stage = std::fs::read_dir(staging.parent().unwrap())
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let original = stage.with_extension("verified");
    fs::rename(&stage, &original).await.unwrap();
    fs::write(&stage, b"substituted").await.unwrap();

    assert_eq!(
        staged.finish(Some(target), false).await.unwrap_err().code,
        ErrorCode::Conflict
    );
    assert!(!path.exists());
    assert_eq!(fs::read(stage).await.unwrap(), b"substituted");
    assert_eq!(fs::read(original).await.unwrap(), b"validated data");
    assert_eq!(
        std::fs::read_dir(staging.parent().unwrap())
            .unwrap()
            .count(),
        2
    );
}

#[tokio::test]
async fn explicit_pack_mirror_token_is_cancelled_and_selection_advances_in_manifest_order() {
    use super::DownloadPlan;
    use std::collections::HashSet;

    let registry = MirrorRegistry::default();
    let first = "https://bmclapi2.bangbang93.com/mod.jar";
    let second = "https://cdn.modrinth.com/data/p/mod.jar";
    let third = "https://cdn2.example.org/mod.jar";
    let mut base = item("mod.jar".into(), b"unused");
    base.url = first.into();
    let plan = DownloadPlan {
        item: base,
        fallback_urls: vec![second.into(), third.into()],
        sha512: None,
    };
    let mut attempted = HashSet::new();
    let (mirror, url) = plan
        .next_candidate(&registry, &registry.active_snapshots(), &attempted)
        .unwrap();
    assert_eq!((mirror.mirror.id(), url.as_str()), ("bmclapi", first));
    registry.set_mirror_enabled("bmclapi", false);
    assert!(mirror.cancel_token.is_cancelled());
    let (mirror, url) = plan
        .next_candidate(&registry, &registry.active_snapshots(), &attempted)
        .unwrap();
    assert_eq!((mirror.mirror.id(), url.as_str()), ("mojang", second));
    attempted.insert((mirror.mirror.id(), url));
    assert_eq!(
        plan.next_candidate(&registry, &registry.active_snapshots(), &attempted)
            .unwrap()
            .1,
        third
    );
}

#[tokio::test]
async fn pack_sha512_is_verified_before_reusing_or_publishing_a_staged_file() {
    use super::DownloadPlan;
    use sha2::Sha512;
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("pack.jar");
    let mut base = item(dest.clone(), b"good");
    base.hash = None;
    let mut plan = DownloadPlan {
        item: base,
        fallback_urls: vec![],
        sha512: Some(hex::encode(Sha512::digest(b"good"))),
    };
    let mut staged =
        fs::File::from_std(std::fs::File::create_new(dir.path().join("stage")).unwrap());
    staged.write_all(b"evil").await.unwrap();
    staged.flush().await.unwrap();
    let staged = fs::File::open(dir.path().join("stage")).await.unwrap();
    assert!(!super::verify::verify_staged_file(&plan, &staged, 4, None)
        .await
        .unwrap());
    assert!(!dest.exists());
    fs::write(&dest, b"evil").await.unwrap();
    let target = bind_destination(&dest).await.unwrap();
    assert_eq!(
        super::verify::matching_destination_size(target.clone(), &plan)
            .await
            .unwrap(),
        None
    );
    fs::write(&dest, b"good").await.unwrap();
    assert_eq!(
        super::verify::matching_destination_size(target, &plan)
            .await
            .unwrap(),
        Some(4)
    );
    plan.sha512 = None;
    let expected = hex::encode(sha1::Sha1::digest(b"good"));
    plan.item.hash = Some(HashSpec::Sha1(expected.clone()));
    assert!(
        !super::verify::verify_staged_file(&plan, &staged, 4, Some(&expected))
            .await
            .unwrap()
    );
}
