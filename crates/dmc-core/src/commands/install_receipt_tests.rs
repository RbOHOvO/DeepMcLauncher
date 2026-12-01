//! 通过缓存发布记录驱动真实命令分派，离线校验禁止分发时的回执与事务边界。

use std::time::Duration;

use serde_json::json;
use tokio_util::sync::CancellationToken;

use super::*;
use crate::app::meta_cache::MetaCache;
use crate::commands::{CommandDispatcher, DispatchChannel};
use crate::storage::FsPaths;
use crate::{AppCore, CallRequest};

#[tokio::test]
async fn restricted_releases_return_manual_receipts_for_every_install_command() {
    let tmp = tempfile::tempdir().unwrap();
    let core = AppCore::open(FsPaths::from_roots(
        tmp.path().join("app"),
        tmp.path().join("data"),
    ))
    .unwrap();
    let dispatcher = CommandDispatcher::new(core.clone(), DispatchChannel::DesktopUi);
    let call = |command: &str, params| CallRequest {
        command: command.to_owned(),
        params,
        confirm_token: None,
    };
    dispatcher
        .dispatch(
            call(
                "instance.create",
                json!({
                    "id": "player", "name": "Player", "mc_version": "1.21.1"
                }),
            ),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let revision = core.load_instance("player").unwrap().mutation_rev;
    for (source, project, version, external_url) in [
        (
            "bbsmc",
            "bbsmc:demo",
            "6",
            "https://pan.example.org/download/demo",
        ),
        (
            "curseforge",
            "cf:42",
            "6",
            "https://www.curseforge.com/projects/42/files/6",
        ),
    ] {
        // 指定发布 ID 时两种来源都读取无过滤的版本列表，覆盖模组、资源和整合包三个解析入口。
        let (prefix, identity, files) = if source == "bbsmc" {
            (
                "bbsmc_versions:",
                json!("demo"),
                json!([{"primary": true, "filename": "release.zip", "url": external_url}]),
            )
        } else {
            // 禁止分发的发布即使省去整个文件列表，也仍有可供手动下载的官方页面。
            ("cf_versions:", json!(42), json!([]))
        };
        let key = MetaCache::hash_key(prefix, &json!([identity, [], []]).to_string());
        core.meta_cache().put_json(
            None,
            &key,
            &json!([{
                "id": version, "project_id": project, "source": source,
                "game_versions": ["1.21.1"], "loaders": [],
                "third_party_download_allowed": false,
                "files": files
            }]),
            Duration::from_secs(60),
        );

        for (command, kind) in [
            ("mod.install", "mod"),
            ("content.install", "mod"),
            ("content.install", "modpack"),
            ("content.install", "resourcepack"),
            ("content.install", "shader"),
            ("content.install", "datapack"),
        ] {
            let mut params = json!({
                "instance_id":"player", "source":source, "project_id_or_slug":project, "version_id":version,
            });
            if command == "content.install" {
                params["content_kind"] = json!(kind);
            }
            let reply = dispatcher
                .dispatch(call(command, params), CancellationToken::new())
                .await
                .unwrap();
            assert_eq!(reply["installed"], false);
            assert_eq!(reply["requires_manual_download"], true);
            assert_eq!(reply["external_download_url"], external_url);
            assert_eq!(reply["content_kind"], kind);
        }
    }
    assert_eq!(core.load_instance("player").unwrap().mutation_rev, revision);
}

#[test]
fn installed_receipt_preserves_report_fields_and_manual_links_use_browser_checks() {
    let reply = installed(json!({"mutation_rev": 3})).unwrap();
    assert_eq!(
        reply,
        json!({"installed":true, "requires_manual_download":false, "mutation_rev":3})
    );
    let version = serde_json::from_value(json!({"id":"v"})).unwrap();
    for url in [
        "https://user@host.test/path",
        "file:///tmp/test",
        "https://example.org/a\nb",
    ] {
        let page = "https://bbsmc.net/mod/demo";
        let reply = manual_download("bbsmc", "mod", "bbsmc:demo", &version, Some(url), page, "");
        assert_eq!(reply["external_url"], page);
        assert_eq!(reply["external_download_url"], page);
    }
}
