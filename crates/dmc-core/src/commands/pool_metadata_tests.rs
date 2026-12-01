//! 以本地已核验暂存文件覆盖下载后校验与发布路径。

use super::*;
use crate::commands::{CommandDispatcher, DispatchChannel};
use crate::storage::FsPaths;
use crate::{AppCore, CallRequest};
use tokio_util::sync::CancellationToken;

fn fixture() -> (tempfile::TempDir, SharedPool, CommandDispatcher) {
    let temporary = tempfile::tempdir().unwrap();
    let paths = FsPaths::from_roots(temporary.path().join("app"), temporary.path().join("data"));
    let pool = SharedPool::from_data_root(&paths.data_root);
    let dispatcher =
        CommandDispatcher::new(AppCore::open(paths).unwrap(), DispatchChannel::DesktopUi);
    (temporary, pool, dispatcher)
}

fn invocation<'a>(dispatcher: &'a CommandDispatcher, request: &'a CallRequest) -> Invocation<'a> {
    Invocation {
        dispatcher,
        request,
        cancel: CancellationToken::new(),
        confirmed: false,
        session_id: None,
        call_id: None,
    }
}

#[tokio::test]
async fn downloaded_metadata_is_validated_before_publication() {
    let (_temporary, pool, dispatcher) = fixture();
    let request = CallRequest {
        command: "mc.install_instance".into(),
        params: serde_json::json!({}),
        confirm_token: None,
    };
    let ctx = invocation(&dispatcher, &request);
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

#[tokio::test]
async fn launch_recovers_client_download_information_from_verified_metadata() {
    use crate::app::meta_cache::MetaCache;
    use serde_json::json;

    let (_temporary, pool, dispatcher) = fixture();
    let request = CallRequest {
        command: "mc.launch".into(),
        params: json!({}),
        confirm_token: None,
    };
    let ctx = invocation(&dispatcher, &request);
    let path = pool.version_json_path("1.21.1").unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, br#"{"id":"1.21.1","mainClass":"Main"}"#).unwrap();
    let manifest = json!({
        "id": "1.21.1", "mainClass": "Main",
        "downloads": {"client": {
            "url": "https://example.invalid/client.jar", "size": 3,
            "sha1": hex::encode(Sha1::digest(b"jar"))
        }}
    });
    let bytes = serde_json::to_vec(&manifest).unwrap();
    std::fs::write(path.with_extension("json.incoming"), &bytes).unwrap();
    let scope = MetaCache::mirror_scope(ctx.core().mirrors());
    ctx.core().meta_cache().put_json(
        None,
        &format!("mc_manifest:{scope}"),
        &json!({
            "latest": {"release":"1.21.1", "snapshot":"1.21.1"},
            "versions": [{"id":"1.21.1", "type":"release", "time":"", "releaseTime":"",
                "url":"https://example.invalid/version.json", "sha1":hex::encode(Sha1::digest(&bytes))}]
        }),
        std::time::Duration::from_secs(60),
    );

    let version = load_launch_version(&ctx, &pool, "1.21.1").await.unwrap();
    assert_eq!(version.downloads.unwrap().client.unwrap().size, 3);
    assert_eq!(std::fs::read(path).unwrap(), bytes);
}
