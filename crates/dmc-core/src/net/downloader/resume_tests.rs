//! 无需监听端口，直接验证 HTTP 416 在真实暂存文件上的发布与重试决策。

use super::*;
use crate::types::{AssetKind, DownloadItem, HashSpec};
use sha1::Sha1;
use sha2::{Digest, Sha256};

#[tokio::test]
async fn only_a_matching_digest_can_publish_a_checkpoint_after_416() {
    let bytes = b"old jar";
    let len = bytes.len() as u64;
    let sha1 = HashSpec::Sha1(hex::encode(Sha1::digest(bytes)));
    let sha256 = HashSpec::Sha256(hex::encode(Sha256::digest(bytes)));
    let stale = HashSpec::Sha256(hex::encode(Sha256::digest(b"new jar")));
    for (hash, expected_size, decision) in [
        (None, None, RangeRecovery::Restart),
        (None, Some(len), RangeRecovery::Restart),
        (Some(stale), Some(len), RangeRecovery::Restart),
        (Some(sha1.clone()), Some(len + 1), RangeRecovery::Restart),
        (Some(sha1), None, RangeRecovery::Verified),
        (Some(sha256), Some(len), RangeRecovery::Verified),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("library.part");
        tokio::fs::write(&path, bytes).await.unwrap();
        let staged = File::options()
            .read(true)
            .write(true)
            .open(&path)
            .await
            .unwrap();
        let item = DownloadItem {
            url: "https://example.org/library.jar".into(),
            dest_path: dir.path().join("library.jar"),
            hash,
            expected_size,
            asset_kind: AssetKind::Library,
            allow_mirrors: true,
        };
        assert_eq!(
            recover_after_416(&item.into(), &staged, len).await.unwrap(),
            decision
        );
        let remaining = tokio::fs::read(path).await.unwrap();
        match decision {
            RangeRecovery::Restart => assert!(remaining.is_empty()),
            RangeRecovery::Verified => assert_eq!(remaining, bytes),
        }
    }
}

#[tokio::test]
async fn bad_partial_digest_removes_named_checkpoint_and_allows_one_clean_attempt() {
    use super::super::staging::{bind_destination, lock_destination};
    use super::super::verify::part_path_for;
    use tokio::io::{AsyncSeekExt, AsyncWriteExt};
    use tokio_util::sync::CancellationToken;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("library.jar");
    let target = bind_destination(&path).await.unwrap();
    let cancel = CancellationToken::new();
    let _guard = lock_destination(&target, &cancel, &cancel).await.unwrap();
    let checkpoint = part_path_for(&path);
    std::fs::create_dir_all(checkpoint.parent().unwrap()).unwrap();
    std::fs::write(&checkpoint, b"bad").unwrap();
    let mut staged = StagedDownload::begin(target.clone(), Some(7))
        .await
        .unwrap();
    staged.file.write_all(b"-jar").await.unwrap();
    staged.file.flush().await.unwrap();
    let plan = DownloadItem {
        url: "https://example.org/library.jar".into(),
        dest_path: path,
        hash: Some(HashSpec::Sha256(hex::encode(Sha256::digest(b"new-jar")))),
        expected_size: Some(7),
        asset_kind: AssetKind::Library,
        allow_mirrors: true,
    }
    .into();
    assert_eq!(
        verify_body(&plan, &mut staged, 7, None, true, false)
            .await
            .unwrap(),
        BodyDecision::Restart
    );
    assert!(!checkpoint.exists());
    assert_eq!(staged.file.metadata().await.unwrap().len(), 0);
    assert_eq!(
        verify_body(&plan, &mut staged, 0, None, false, true)
            .await
            .unwrap(),
        BodyDecision::Fail
    );
    staged.file.rewind().await.unwrap();
    staged.file.write_all(b"new-jar").await.unwrap();
    staged.file.flush().await.unwrap();
    assert_eq!(
        verify_body(&plan, &mut staged, 7, None, false, true)
            .await
            .unwrap(),
        BodyDecision::Publish
    );
    staged.finish(Some(target), false).await.unwrap();
}
