//! 以本地已核验暂存文件覆盖下载后校验与发布路径。

use super::*;
use crate::commands::{CommandDispatcher, DispatchChannel};
use crate::storage::FsPaths;
use crate::{AppCore, CallRequest};
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn downloaded_metadata_is_validated_before_publication() {
    let temporary = tempfile::tempdir().unwrap();
    let paths = FsPaths::from_roots(temporary.path().join("app"), temporary.path().join("data"));
    let pool = SharedPool::from_data_root(&paths.data_root);
    let dispatcher =
        CommandDispatcher::new(AppCore::open(paths).unwrap(), DispatchChannel::DesktopUi);
    let request = CallRequest {
        command: "mc.install_instance".into(),
        params: serde_json::json!({}),
        confirm_token: None,
    };
    let ctx = Invocation {
        dispatcher: &dispatcher,
        request: &request,
        cancel: CancellationToken::new(),
        confirmed: false,
        session_id: None,
    };
    let (target, _lock) = lock_metadata(&ctx, &pool.version_json_path("1.21.1").unwrap())
        .await
        .unwrap();

    for (bytes, should_publish) in [
        (
            br#"{"id":"1.21.1","mainClass":"Main","assets":"../outside"}"#.as_slice(),
            false,
        ),
        (
            br#"{"id":"1.21.1","mainClass":"Main","assets":"legacy"}"#.as_slice(),
            true,
        ),
    ] {
        let staging = target.sibling(Path::new("1.21.1.json.incoming")).unwrap();
        staging.replace(|file| Ok(file.write_all(bytes)?)).unwrap();
        let pool = pool.clone();
        let result = download_metadata(
            &ctx,
            "version_json",
            target.clone(),
            "https://example.invalid/version.json".into(),
            Some(hex::encode(Sha1::digest(bytes))),
            Some(bytes.len() as u64),
            move |version| validate_version(&pool, "1.21.1", version),
        )
        .await;
        assert!(staging.open().unwrap().is_none());
        if should_publish {
            assert_eq!(result.unwrap().id, "1.21.1");
            assert_eq!(read_target(&target).unwrap().unwrap(), bytes);
        } else {
            assert_eq!(result.unwrap_err().code, ErrorCode::InvalidParams);
            assert!(target.open().unwrap().is_none());
        }
    }
}
