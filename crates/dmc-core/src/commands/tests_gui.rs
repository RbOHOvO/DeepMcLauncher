//! 前端联调 B1 新增 21 条 GUI 指令的离线契约、风控门禁、脱敏与事务测试。

use std::sync::{Arc, Mutex};

use axum::{routing::get, Router};
use chrono::Utc;
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{call, confirmation, create, fixture, request, Approval};
use crate::auth::{AuthCredentialStore, AuthCredentials};
use crate::commands::{export_command_schemas, DispatchChannel, L3Decision};
use crate::mc::SharedPool;
use crate::storage::{TRASH_MAX_AGE_SECS, TRASH_MAX_BYTES};
use crate::types::{AccountKind, AccountRecord, RedactedSecret};
use crate::ErrorCode;

const EXPECTED_GUI_COMMANDS: &[&str] = &[
    "auth.login_microsoft_browser",
    "auth.login_yggdrasil",
    "auth.parse_yggdrasil_shortcut",
    "auth.poll_microsoft_device",
    "auth.remove",
    "auth.start_microsoft_device",
    "auth.yggdrasil_presets",
    "config.set_mirror_enabled",
    "config.set_proxy_credentials",
    "content.get_project",
    "content.list_versions",
    "java.install",
    "java.match",
    "mc.export_script",
    "mc.install_instance",
    "mc.list_loader_versions",
    "mc.list_versions",
    "mod.install",
    "system.disk_space",
    "trash.evict",
    "trash.list",
];

#[test]
fn all_21_gui_commands_are_registered_and_deterministic_in_schema_export() {
    let first = export_command_schemas(None).unwrap();
    let second = export_command_schemas(None).unwrap();
    assert_eq!(
        serde_json::to_vec(&first).unwrap(),
        serde_json::to_vec(&second).unwrap()
    );
    for &cmd in EXPECTED_GUI_COMMANDS {
        assert!(first.contains_key(cmd), "missing GUI command schema: {cmd}");
        let single = export_command_schemas(Some(cmd)).unwrap();
        assert_eq!(single.len(), 1);
        assert_eq!(single[cmd], first[cmd]);
    }
}

#[tokio::test]
async fn microsoft_browser_login_rejects_the_removed_open_browser_option() {
    let (_tmp, dispatcher) = fixture(DispatchChannel::DesktopUi);
    let schemas = export_command_schemas(Some("auth.login_microsoft_browser")).unwrap();
    assert!(
        schemas["auth.login_microsoft_browser"]["params_schema"]["properties"]
            .get("open_browser")
            .is_none()
    );
    let err = call(
        &dispatcher,
        "auth.login_microsoft_browser",
        json!({"open_browser": false}),
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidParams);
}

#[tokio::test]
async fn system_disk_space_and_trash_list_evict_preserve_irreplaceable_local_mods() {
    let (_tmp, dispatcher) = fixture(DispatchChannel::DesktopUi);
    create(&dispatcher).await;

    let disk_info = call(&dispatcher, "system.disk_space", json!({}))
        .await
        .unwrap();
    assert!(disk_info["disks"].is_array());
    assert!(disk_info["app_dir"].is_string());
    assert!(disk_info["data_root"].is_string());
    assert_eq!(disk_info["trash_bytes"], 0);

    let inst_dir = dispatcher.core().instance_dir("sample").unwrap();
    let mods_dir = inst_dir.join("mods");
    std::fs::create_dir_all(&mods_dir).unwrap();
    let local_bytes = vec![b'L'; 128];
    let remote_bytes = vec![b'R'; 256];
    std::fs::write(mods_dir.join("local_precious.jar"), &local_bytes).unwrap();
    std::fs::write(mods_dir.join("remote_cached.jar"), &remote_bytes).unwrap();

    call(
        &dispatcher,
        "mod.remove",
        json!({"instance_id": "sample", "file_name": "local_precious.jar", "has_remote_source": false}),
    )
    .await
    .unwrap();
    call(
        &dispatcher,
        "mod.remove",
        json!({"instance_id": "sample", "file_name": "remote_cached.jar", "has_remote_source": true}),
    )
    .await
    .unwrap();

    let listed = call(&dispatcher, "trash.list", json!({})).await.unwrap();
    assert_eq!(listed["entries"].as_array().unwrap().len(), 2);
    assert_eq!(listed["total_bytes"], 384);
    assert_eq!(listed["max_bytes"], TRASH_MAX_BYTES);
    assert_eq!(listed["max_age_secs"], TRASH_MAX_AGE_SECS);

    // 配额压到 200 字节：优先淘汰 `has_remote_source = true` 的远端缓存包，死保绝版本地包。
    let evicted = call(&dispatcher, "trash.evict", json!({"max_bytes": 200}))
        .await
        .unwrap();
    assert_eq!(evicted["evicted_entries"], 1);
    assert_eq!(evicted["evicted_bytes"], 256);
    assert_eq!(evicted["remaining_bytes"], 128);

    let after = call(&dispatcher, "trash.list", json!({})).await.unwrap();
    let entries = after["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["original_rel_path"], "mods/local_precious.jar");
    assert_eq!(entries[0]["has_remote_source"], false);
}

#[tokio::test]
async fn set_mirror_enabled_cancels_bmclapi_token_immediately_and_set_proxy_credentials_redacts() {
    let (_tmp, dispatcher) = fixture(DispatchChannel::DesktopUi);
    let bmcl_before = dispatcher
        .core()
        .mirrors()
        .mirror_cancel_token("bmclapi")
        .unwrap();
    assert!(!bmcl_before.is_cancelled());

    let res = call(
        &dispatcher,
        "config.set_mirror_enabled",
        json!({"mirror_id": "bmclapi", "enabled": false}),
    )
    .await
    .unwrap();
    assert_eq!(res["enabled"], false);
    assert!(bmcl_before.is_cancelled());
    assert!(
        !dispatcher
            .core()
            .config_snapshot()
            .await
            .mirrors
            .bmclapi
            .enabled
    );

    let reenabled = call(
        &dispatcher,
        "config.set_mirror_enabled",
        json!({"mirror_id": "bmclapi", "enabled": true}),
    )
    .await
    .unwrap();
    assert_eq!(reenabled["enabled"], true);
    assert!(!dispatcher
        .core()
        .mirrors()
        .mirror_cancel_token("bmclapi")
        .unwrap()
        .is_cancelled());

    // L2 代理凭据写入：首次调用触发 ConfirmationRequired，且密码立即进入 Redactor 绝不外泄。
    let secret_pw = "proxy-secret-p@ss-884422";
    let proxy_req = request(
        "config.set_proxy_credentials",
        json!({
            "cred_key": "proxy:main",
            "username": "corp_user",
            "password": secret_pw
        }),
    );
    let err = dispatcher
        .dispatch(proxy_req.clone(), CancellationToken::new())
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::ConfirmationRequired);
    assert!(!err.message.contains(secret_pw));
    assert!(!err.hint.as_deref().unwrap_or_default().contains(secret_pw));

    let confirmed = confirmation(&dispatcher, proxy_req).await;
    let saved = dispatcher
        .dispatch(confirmed, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(saved["cred_key"], "proxy:main");
    assert!(!saved.to_string().contains(secret_pw));

    let vault = dispatcher.core().vault().unwrap();
    assert_eq!(
        vault
            .get("proxy:main:username")
            .unwrap()
            .unwrap()
            .expose_secret(),
        "corp_user"
    );
    assert_eq!(
        vault
            .get("proxy:main:password")
            .unwrap()
            .unwrap()
            .expose_secret(),
        secret_pw
    );

    // 验证后续任意出口出现该密码明文均被自动遮蔽。
    let probe_err = call(&dispatcher, secret_pw, json!({})).await.unwrap_err();
    assert!(!probe_err.message.contains(secret_pw));
    assert!(probe_err.message.contains("<REDACTED:proxy_auth>"));
}

#[tokio::test]
async fn auth_remove_cleans_vault_maintains_default_and_yggdrasil_helpers_work_offline() {
    let (_tmp, dispatcher) = fixture(DispatchChannel::DesktopUi);
    let ms_uuid = Uuid::new_v4();
    let ms_account = AccountRecord {
        id: "ms-1".into(),
        kind: AccountKind::Microsoft,
        username: "MsPlayer".into(),
        uuid: ms_uuid.simple().to_string(),
        cred_key: Some("auth:ms-1".into()),
        ms_client_id: None,
        yggdrasil_api_url: None,
        skin_url: None,
        updated_at: Utc::now().to_rfc3339(),
    };
    let creds = AuthCredentials::Microsoft {
        profile_id: ms_uuid,
        username: "MsPlayer".into(),
        access_token: RedactedSecret::new("ms-access-token-secret-111"),
        refresh_token: RedactedSecret::new("ms-refresh-token-secret-222"),
        expires_at: Utc::now().timestamp() + 3600,
    };
    dispatcher
        .core()
        .save_account_with_credentials(ms_account, &creds, true)
        .await
        .unwrap();
    let offline = call(
        &dispatcher,
        "auth.create_offline",
        json!({"username": "OfflineFallback", "set_as_default": false}),
    )
    .await
    .unwrap();

    assert!(dispatcher
        .core()
        .auth_store()
        .unwrap()
        .load("auth:ms-1")
        .await
        .unwrap()
        .is_some());

    let removed = call(&dispatcher, "auth.remove", json!({"account_id": "ms-1"}))
        .await
        .unwrap();
    assert_eq!(removed["removed_account"]["id"], "ms-1");
    assert_eq!(removed["default_account_id"], offline["id"]);
    assert!(dispatcher
        .core()
        .auth_store()
        .unwrap()
        .load("auth:ms-1")
        .await
        .unwrap()
        .is_none());

    let removed_last = call(
        &dispatcher,
        "auth.remove",
        json!({"account_id": offline["id"]}),
    )
    .await
    .unwrap();
    assert!(removed_last["default_account_id"].is_null());

    // 内置皮肤站预设与拖拽快捷链接离线解析。
    let presets = call(&dispatcher, "auth.yggdrasil_presets", json!({}))
        .await
        .unwrap();
    let preset_arr = presets.as_array().unwrap();
    assert!(preset_arr.len() >= 3);
    assert_eq!(preset_arr[0]["name"], "LittleSkin");

    let parsed = call(
        &dispatcher,
        "auth.parse_yggdrasil_shortcut",
        json!({
            "shortcut_url": "authlib-injector:yggdrasil-server:https%3A%2F%2Flittleskin.cn%2Fapi%2Fyggdrasil"
        }),
    )
    .await
    .unwrap();
    assert_eq!(parsed["api_url"], "https://littleskin.cn/api/yggdrasil");
    assert_eq!(parsed["discovered"], false);
    assert_eq!(parsed["resolved_origin"], "https://littleskin.cn");
    assert_eq!(parsed["cross_origin_redirect"], false);
    assert!(parsed.get("prefetched_base64").is_none());

    assert_eq!(
        call(
            &dispatcher,
            "auth.parse_yggdrasil_shortcut",
            json!({"shortcut_url": "http://insecure.example.com/api"})
        )
        .await
        .unwrap_err()
        .code,
        ErrorCode::AuthFailed
    );
    assert_eq!(
        call(
            &dispatcher,
            "auth.poll_microsoft_device",
            json!({"device_handle_id": "dev_missing"})
        )
        .await
        .unwrap_err()
        .code,
        ErrorCode::NotFound
    );
}

#[tokio::test]
async fn yggdrasil_discovery_command_minimizes_metadata_and_requires_cross_origin_consent() {
    use std::{
        future::IntoFuture,
        sync::atomic::{AtomicUsize, Ordering},
    };

    use axum::{
        http::{header, StatusCode},
        routing::post,
        Json,
    };

    let posted = Arc::new(AtomicUsize::new(0));
    let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target_origin = format!("http://{}", target.local_addr().unwrap());
    let api_url = format!("{target_origin}/api");
    let target_task = tokio::spawn(
        axum::serve(
            target,
            Router::new()
                .route(
                    "/api",
                    get(|| async {
                        Json(json!({
                            "meta": { "serverName": "Skin Server", "implementationName": "Mock" },
                            "skinDomains": ["skins.example.org"],
                            "rawUnknownField": "opaque-metadata-private-value",
                        }))
                    }),
                )
                .route(
                    "/api/authserver/authenticate",
                    post({
                        let posted = posted.clone();
                        move || async move {
                            posted.fetch_add(1, Ordering::Relaxed);
                            StatusCode::UNAUTHORIZED
                        }
                    }),
                ),
        )
        .into_future(),
    );

    let entry = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let shortcut_url = format!("http://{}/entry", entry.local_addr().unwrap());
    let entry_task = tokio::spawn(
        axum::serve(
            entry,
            Router::new().route(
                "/entry",
                get({
                    let api_url = api_url.clone();
                    move || async move {
                        (
                            StatusCode::TEMPORARY_REDIRECT,
                            [(header::LOCATION, api_url)],
                        )
                    }
                }),
            ),
        )
        .into_future(),
    );

    let (_tmp, dispatcher) = fixture(DispatchChannel::DesktopUi);
    let discovered = call(
        &dispatcher,
        "auth.parse_yggdrasil_shortcut",
        json!({"shortcut_url": shortcut_url, "discover": true}),
    )
    .await
    .unwrap();
    assert_eq!(discovered["api_url"], api_url);
    assert_eq!(discovered["resolved_origin"], target_origin);
    assert_eq!(discovered["cross_origin_redirect"], true);
    assert_eq!(discovered["server_name"], "Skin Server");
    assert_eq!(discovered["implementation_name"], "Mock");
    assert_eq!(discovered["skin_domains"], json!(["skins.example.org"]));
    assert!(discovered.get("prefetched_base64").is_none());
    assert!(!discovered
        .to_string()
        .contains("opaque-metadata-private-value"));

    let mut credentials = json!({
        "server_url": shortcut_url,
        "username": "test-user",
        "password": "test-password",
    });
    let err = call(&dispatcher, "auth.login_yggdrasil", credentials.clone())
        .await
        .unwrap_err();
    assert_eq!(err.hint, Some(format!("resolved_origin={target_origin}")));
    assert_eq!(posted.load(Ordering::Relaxed), 0);

    credentials["confirmed_api_origin"] = json!(target_origin);
    let err = call(&dispatcher, "auth.login_yggdrasil", credentials)
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::AuthFailed);
    assert_eq!(posted.load(Ordering::Relaxed), 1);

    target_task.abort();
    entry_task.abort();
}

#[tokio::test]
async fn java_match_is_metadata_driven_up_to_java_25_and_export_script_enforces_l3_and_redaction() {
    let (tmp, dispatcher) = fixture(DispatchChannel::OfflineCli);
    create(&dispatcher).await;

    let m26 = call(&dispatcher, "java.match", json!({"mc_version": "26.1"}))
        .await
        .unwrap();
    assert_eq!(m26["plan"]["required_major"], 25);
    assert!(m26["rosetta"]["state"].is_string());

    let pool = SharedPool::from_data_root(&dispatcher.core().paths().unwrap().data_root);
    let vjson_path = pool.version_json_path("1.21.1").unwrap();
    std::fs::create_dir_all(vjson_path.parent().unwrap()).unwrap();
    std::fs::write(
        &vjson_path,
        serde_json::to_vec(&json!({
            "id": "1.21.1",
            "mainClass": "net.minecraft.client.main.Main",
            "javaVersion": { "component": "java-runtime-delta", "majorVersion": 21 },
            "libraries": [],
            "arguments": {
                "jvm": ["-cp", "${classpath}"],
                "game": ["--username", "${auth_player_name}", "--accessToken", "${auth_access_token}"]
            }
        }))
        .unwrap(),
    )
    .unwrap();

    // 注入带敏感令牌的微软账号与敏感 JVM 属性，验证 L1 预览彻底脱敏。
    let ms_uuid = Uuid::new_v4();
    let token_secret = "online-mc-access-token-secret-556677";
    let jvm_secret = "inline-proxy-pass-998877";
    dispatcher
        .core()
        .save_account_with_credentials(
            AccountRecord {
                id: "ms-script".into(),
                kind: AccountKind::Microsoft,
                username: "Builder".into(),
                uuid: ms_uuid.simple().to_string(),
                cred_key: Some("auth:ms-script".into()),
                ms_client_id: None,
                yggdrasil_api_url: None,
                skin_url: None,
                updated_at: Utc::now().to_rfc3339(),
            },
            &AuthCredentials::Microsoft {
                profile_id: ms_uuid,
                username: "Builder".into(),
                access_token: RedactedSecret::new(token_secret),
                refresh_token: RedactedSecret::new("refresh-secret-334455"),
                expires_at: Utc::now().timestamp() + 3600,
            },
            true,
        )
        .await
        .unwrap();
    let mut inst = dispatcher.core().load_instance("sample").unwrap();
    inst.runtime.extra_jvm_args = vec![format!("-Dhttp.proxyPassword={jvm_secret}")];
    dispatcher.core().save_instance(&mut inst).await.unwrap();

    let preview = call(
        &dispatcher,
        "mc.export_script",
        json!({"instance_id": "sample", "platform": "posix_sh"}),
    )
    .await
    .unwrap();
    let script_text = preview["script"].as_str().unwrap();
    assert!(script_text.contains("${DMC_ACCESS_TOKEN:-0}"));
    assert!(script_text.contains("<REDACTED:proxy_auth>"));
    assert!(!script_text.contains(token_secret));
    assert!(!script_text.contains(jvm_secret));
    assert!(preview["output_path"].is_null());

    // 传宿主机 `output_path` 升格为 L3：离线 CLI 返 GuiNotConnected，桌面未批准不写盘，批准后原子落盘。
    let host_script = tmp.path().join("launch-sample.sh");
    assert_eq!(
        call(
            &dispatcher,
            "mc.export_script",
            json!({"instance_id": "sample", "output_path": host_script})
        )
        .await
        .unwrap_err()
        .code,
        ErrorCode::GuiNotConnected
    );
    assert!(!host_script.exists());

    let denied = dispatcher
        .for_channel(DispatchChannel::DesktopUi)
        .with_l3_approval_handler(Arc::new(Approval {
            decision: L3Decision::Denied,
            requests: Mutex::default(),
        }));
    assert_eq!(
        call(
            &denied,
            "mc.export_script",
            json!({"instance_id": "sample", "output_path": host_script})
        )
        .await
        .unwrap_err()
        .code,
        ErrorCode::ApprovalDenied
    );
    assert!(!host_script.exists());

    let approved = dispatcher
        .for_channel(DispatchChannel::DesktopUi)
        .with_l3_approval_handler(Arc::new(Approval {
            decision: L3Decision::Approved,
            requests: Mutex::default(),
        }));
    let written = call(
        &approved,
        "mc.export_script",
        json!({"instance_id": "sample", "output_path": host_script}),
    )
    .await
    .unwrap();
    assert!(host_script.is_file());
    let disk_script = std::fs::read_to_string(&host_script).unwrap();
    assert_eq!(disk_script, written["script"].as_str().unwrap());
    assert!(!disk_script.contains(token_secret));
}

#[tokio::test]
async fn mod_install_executes_5_step_transaction_on_formal_instance_and_isolates_clone() {
    let (_tmp, dispatcher) = fixture(DispatchChannel::DesktopUi);
    create(&dispatcher).await;

    let jar_bytes = b"PK\x03\x04fake-mod-jar-payload".to_vec();
    let expected_sha256 = hex::encode(Sha256::digest(&jar_bytes));
    let payload = jar_bytes.clone();
    let app = Router::new().route(
        "/sodium-demo.jar",
        get(move || async move { payload.clone() }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let url = format!("http://{addr}/sodium-demo.jar");

    // 错误哈希必须硬拒绝且绝不污染实例修订号。
    assert_eq!(
        call(
            &dispatcher,
            "mod.install",
            json!({
                "instance_id": "sample",
                "download_url": url,
                "file_name": "sodium-demo.jar",
                "expected_sha256": "0".repeat(64)
            }),
        )
        .await
        .unwrap_err()
        .code,
        ErrorCode::HashMismatch
    );
    assert_eq!(
        dispatcher
            .core()
            .load_instance("sample")
            .unwrap()
            .mutation_rev,
        0
    );

    // 正式实例安装：拍前置快照、递增 mutation_rev。
    let formal = call(
        &dispatcher,
        "mod.install",
        json!({
            "instance_id": "sample",
            "download_url": url,
            "file_name": "sodium-demo.jar",
            "expected_sha256": expected_sha256
        }),
    )
    .await
    .unwrap();
    assert_eq!(formal["mutation_rev"], 1);
    assert!(formal["pre_snapshot_id"].is_string());
    assert!(dispatcher
        .core()
        .instance_dir("sample")
        .unwrap()
        .join("mods/sodium-demo.jar")
        .is_file());

    // 隔离副本安装：仅写副本目录，正式实例修订号与 mods 目录不发生变动。
    let clone = call(
        &dispatcher,
        "instance.clone",
        json!({"instance_id": "sample"}),
    )
    .await
    .unwrap();
    let clone_id = clone["clone_id"].as_str().unwrap();
    let clone_res = call(
        &dispatcher,
        "mod.install",
        json!({
            "instance_id": "sample",
            "clone_id": clone_id,
            "download_url": url,
            "file_name": "extra-clone-only.jar",
            "expected_sha256": expected_sha256
        }),
    )
    .await
    .unwrap();
    assert_eq!(
        clone_res["changed_paths"],
        json!(["mods/extra-clone-only.jar"])
    );
    assert!(!dispatcher
        .core()
        .instance_dir("sample")
        .unwrap()
        .join("mods/extra-clone-only.jar")
        .exists());
    assert_eq!(
        dispatcher
            .core()
            .load_instance("sample")
            .unwrap()
            .mutation_rev,
        1
    );
    server.abort();
}

#[tokio::test]
async fn curseforge_api_key_commands_encrypt_redact_and_never_echo_plaintext() {
    let (_tmp, dispatcher) = fixture(DispatchChannel::DesktopUi);
    let initial = call(&dispatcher, "content.curseforge_key_status", json!({}))
        .await
        .unwrap();
    assert_eq!(initial, json!({ "has_api_key": false }));

    let fake_key = "$2a$10$FakeUnitTestCurseForgeKeyValueForRedactionCheck000";
    let saved = call(
        &dispatcher,
        "content.set_curseforge_api_key",
        json!({ "api_key": fake_key }),
    )
    .await
    .unwrap();
    assert_eq!(saved, json!({ "has_api_key": true }));
    assert!(!saved.to_string().contains(fake_key));

    let status = call(&dispatcher, "content.curseforge_key_status", json!({}))
        .await
        .unwrap();
    assert_eq!(status, json!({ "has_api_key": true }));
    assert!(!status.to_string().contains(fake_key));

    // 密钥已登记至 Redactor（标签 api_key），任何出口错误都不会泄露明文。
    let probe = call(&dispatcher, fake_key, json!({})).await.unwrap_err();
    assert!(!probe.message.contains(fake_key));
    assert!(probe.message.contains("<REDACTED:api_key>"));

    // 清除密钥后恢复未配置状态。
    let cleared = call(
        &dispatcher,
        "content.set_curseforge_api_key",
        json!({ "api_key": null }),
    )
    .await
    .unwrap();
    assert_eq!(cleared, json!({ "has_api_key": false }));
}
