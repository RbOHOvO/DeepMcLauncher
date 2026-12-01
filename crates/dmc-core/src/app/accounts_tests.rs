//! 账号配置与加密凭据一致性，以及代理凭据命名空间回归测试。

use tempfile::TempDir;

use super::*;
use crate::storage::{ConfigStore, FsPaths};
use crate::ErrorCode;

fn fixture() -> (TempDir, AppCore) {
    let dir = tempfile::tempdir().unwrap();
    let paths = FsPaths::from_roots(dir.path().join("app"), dir.path().join("data"));
    let core = AppCore::open(paths).unwrap();
    (dir, core)
}

fn microsoft_account(id: &str) -> (AccountRecord, AuthCredentials) {
    let uuid = Uuid::new_v4();
    let account = AccountRecord {
        id: id.to_owned(),
        kind: AccountKind::Microsoft,
        username: "Player".into(),
        uuid: uuid.simple().to_string(),
        cred_key: Some("  auth:shared  ".into()),
        ms_client_id: None,
        yggdrasil_api_url: None,
        skin_url: None,
        updated_at: "2026-01-01T00:00:00Z".into(),
    };
    let credentials = AuthCredentials::Microsoft {
        profile_id: uuid,
        username: "Player".into(),
        access_token: RedactedSecret::new("test-access-token"),
        refresh_token: RedactedSecret::new("test-refresh-token"),
        expires_at: 0,
    };
    (account, credentials)
}

#[tokio::test]
async fn account_save_and_remove_keep_config_and_vault_consistent() {
    let (_dir, core) = fixture();
    let (account, credentials) = microsoft_account("player");
    let store = ConfigStore::new(&core.paths().unwrap().app_dir);
    for _ in 0..4 {
        core.save_account_with_credentials(account.clone(), &credentials, true)
            .await
            .unwrap();

        let (removed, saved) = tokio::join!(
            core.remove_account(&account.id),
            core.save_account_with_credentials(account.clone(), &credentials, true),
        );
        removed.unwrap();
        saved.unwrap();

        let persisted = store.load().unwrap();
        let present = persisted.accounts.iter().any(|a| a.id == account.id);
        let credentials = core
            .auth_store()
            .unwrap()
            .load("auth:shared")
            .await
            .unwrap();
        assert_eq!(present, credentials.is_some());
    }
}

#[tokio::test]
async fn account_removal_preserves_shared_credentials_and_failed_upsert_cleans_orphans() {
    let (_dir, core) = fixture();
    let (mut account, credentials) = microsoft_account("player");
    account.ms_client_id = Some(" ".into());
    assert_eq!(
        core.save_account_with_credentials(account.clone(), &credentials, true)
            .await
            .unwrap_err()
            .code,
        ErrorCode::InvalidParams
    );
    assert!(core
        .auth_store()
        .unwrap()
        .load("auth:shared")
        .await
        .unwrap()
        .is_none());

    account.ms_client_id = None;
    core.save_account_with_credentials(account.clone(), &credentials, true)
        .await
        .unwrap();
    let mut alias = account.clone();
    alias.id = "another".into();
    core.upsert_account(alias, false).await.unwrap();
    core.remove_account(&account.id).await.unwrap();
    assert!(core
        .auth_store()
        .unwrap()
        .load("auth:shared")
        .await
        .unwrap()
        .is_some());
    core.remove_account("another").await.unwrap();
    assert!(core
        .auth_store()
        .unwrap()
        .load("auth:shared")
        .await
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn proxy_saves_cannot_delete_foreign_vault_entries() {
    let (_dir, core) = fixture();
    let vault = core.vault().unwrap();
    vault
        .set(
            "ai_profile:demo",
            RedactedSecret::new("test-foreign-secret"),
        )
        .unwrap();
    let error = core
        .save_proxy_credentials(
            "ai_profile:demo",
            "user",
            RedactedSecret::new("test-proxy-secret"),
        )
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::InvalidParams);
    assert_eq!(
        vault
            .get("ai_profile:demo")
            .unwrap()
            .unwrap()
            .expose_secret(),
        "test-foreign-secret"
    );

    vault
        .set("proxy:old", RedactedSecret::new("old:old-password"))
        .unwrap();
    let settings = crate::types::NetworkSettings {
        proxy_cred_key: Some("proxy:old".into()),
        ..Default::default()
    };
    let loaded =
        super::super::instances::load_proxy_credentials_async(vault, core.redactor(), &settings)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(loaded.username, "old");
    core.save_proxy_credentials(
        " proxy:old ",
        "new",
        RedactedSecret::new("test-proxy-secret"),
    )
    .await
    .unwrap();
    assert!(vault.get("proxy:old").unwrap().is_none());
    assert_eq!(
        super::super::instances::load_proxy_credentials(vault, core.redactor(), &settings)
            .unwrap()
            .unwrap()
            .username,
        "new"
    );
}

#[tokio::test]
async fn microsoft_client_id_round_trips_and_selects_the_refresh_provider() {
    let (_dir, core) = fixture();
    let (mut account, creds) = microsoft_account("player");
    let old_json = serde_json::to_value(&account).unwrap();
    assert!(old_json.get("ms_client_id").is_none());
    let old_account: AccountRecord = serde_json::from_value(old_json).unwrap();
    assert!(core
        .microsoft_provider_for_account(&old_account)
        .unwrap()
        .is_none());

    account.ms_client_id = Some("  fake-test-client-id  ".into());
    core.save_account_with_credentials(account, &creds, true)
        .await
        .unwrap();
    let persisted = ConfigStore::new(&core.paths().unwrap().app_dir)
        .load()
        .unwrap();
    let stored = &persisted.accounts[0];
    assert_eq!(stored.ms_client_id.as_deref(), Some("fake-test-client-id"));
    let json = serde_json::to_value(stored).unwrap();
    assert_eq!(
        serde_json::from_value::<AccountRecord>(json).unwrap(),
        *stored
    );
    let provider = core
        .microsoft_provider_for_account(stored)
        .unwrap()
        .unwrap();
    assert_eq!(provider.client_id().unwrap(), "fake-test-client-id");
}

#[tokio::test]
async fn upsert_waits_for_credential_lock_then_rejects_deleted_key() {
    let (_dir, core) = fixture();
    let (account, credentials) = microsoft_account("original");
    core.save_account_with_credentials(account.clone(), &credentials, true)
        .await
        .unwrap();
    let lock = core.cred_key_locks.lock("auth:shared").await;
    let mut waiting = account.clone();
    waiting.id = "waiting".into();
    let upsert = core.upsert_account(waiting, false);
    tokio::pin!(upsert);
    assert!(futures_util::poll!(&mut upsert).is_pending());
    core.persistent()
        .unwrap()
        .auth_store
        .remove("auth:shared")
        .await
        .unwrap();
    drop(lock);
    assert_eq!(upsert.await.unwrap_err().code, ErrorCode::NotFound);
    assert!(core
        .config_snapshot()
        .await
        .accounts
        .iter()
        .all(|a| a.id != "waiting"));
}

#[tokio::test]
async fn failed_account_config_write_restores_shared_vault_credentials() {
    let (_dir, core) = fixture();
    let (account, credentials) = microsoft_account("original");
    core.save_account_with_credentials(account.clone(), &credentials, true)
        .await
        .unwrap();
    let mut alias = account;
    alias.id = "shared".into();
    core.upsert_account(alias, false).await.unwrap();
    let (candidate, mut replacement) = microsoft_account("cannot-commit");
    let AuthCredentials::Microsoft { access_token, .. } = &mut replacement else {
        unreachable!()
    };
    *access_token = RedactedSecret::new("replacement-token");
    let config = core.paths().unwrap().app_dir.join("config.toml");
    std::fs::remove_file(&config).unwrap();
    std::fs::create_dir(&config).unwrap();

    assert!(core
        .save_account_with_credentials(candidate, &replacement, false)
        .await
        .is_err());
    let previous = core
        .auth_store()
        .unwrap()
        .load("auth:shared")
        .await
        .unwrap()
        .unwrap();
    let AuthCredentials::Microsoft { access_token, .. } = previous else {
        unreachable!()
    };
    assert_eq!(access_token.expose_secret(), "test-access-token");
    assert_eq!(core.config_snapshot().await.accounts.len(), 2);
}

#[tokio::test]
async fn startup_reads_legacy_proxy_key_and_rejects_new_reserved_key() {
    let (_dir, core) = fixture();
    let paths = core.paths().unwrap().clone();
    core.vault()
        .unwrap()
        .update_batch(&[
            VaultOp::set("legacy_proxy:username", RedactedSecret::new("legacy-user")),
            VaultOp::set(
                "legacy_proxy:password",
                RedactedSecret::new("legacy-password"),
            ),
        ])
        .unwrap();
    let mut config = core.config_snapshot().await;
    config.network.proxy_cred_key = Some("legacy_proxy".into());
    ConfigStore::new(&paths.app_dir).save(&config).unwrap();
    drop(core);

    let reopened = AppCore::open(paths).unwrap();
    {
        let creds = reopened
            .persistent()
            .unwrap()
            .live_auth_network
            .read()
            .unwrap();
        assert_eq!(creds.1.as_ref().unwrap().username, "legacy-user");
    }
    let unchanged = reopened.mutate_config(|_| Ok(())).await.unwrap();
    assert_eq!(
        unchanged.network.proxy_cred_key.as_deref(),
        Some("legacy_proxy")
    );
    let invalid = reopened
        .mutate_config(|config| {
            config.network.proxy_cred_key = Some("new-non-proxy-key".into());
            Ok(())
        })
        .await
        .unwrap_err();
    assert_eq!(invalid.code, ErrorCode::InvalidParams);
    assert_eq!(
        reopened
            .save_proxy_credentials("ai_profile:foo", "user", RedactedSecret::new("pw"),)
            .await
            .unwrap_err()
            .code,
        ErrorCode::InvalidParams
    );
}

#[tokio::test]
async fn upsert_rejects_keyless_online_accounts() {
    let (_dir, core) = fixture();
    let (mut account, _) = microsoft_account("keyless");
    account.cred_key = None;
    for kind in [AccountKind::Microsoft, AccountKind::Yggdrasil] {
        account.kind = kind;
        assert_eq!(
            core.upsert_account(account.clone(), true)
                .await
                .unwrap_err()
                .code,
            ErrorCode::InvalidParams
        );
    }
    assert!(core.config_snapshot().await.accounts.is_empty());
    assert!(ConfigStore::new(&core.paths().unwrap().app_dir)
        .load()
        .unwrap()
        .accounts
        .is_empty());
}

#[tokio::test]
async fn save_microsoft_login_deduplicates_same_uuid_and_reuses_id_and_cred_key() {
    let (_dir, core) = fixture();
    let uuid = Uuid::new_v4();
    let first_account = AccountRecord {
        id: "ms-orig".into(),
        kind: AccountKind::Microsoft,
        username: "OldName".into(),
        uuid: uuid.simple().to_string(),
        cred_key: Some("auth:ms-orig".into()),
        ms_client_id: Some("old-client-id".into()),
        yggdrasil_api_url: None,
        skin_url: None,
        updated_at: "2026-01-01T00:00:00Z".into(),
    };
    let first_creds = AuthCredentials::Microsoft {
        profile_id: uuid,
        username: "OldName".into(),
        access_token: RedactedSecret::new("initial-access"),
        refresh_token: RedactedSecret::new("initial-refresh"),
        expires_at: 100,
    };
    let saved_first = core
        .save_microsoft_login(first_account, &first_creds, true)
        .await
        .unwrap();
    assert_eq!(saved_first.id, "ms-orig");

    let relogin_account = AccountRecord {
        id: "ms-duplicate".into(),
        kind: AccountKind::Microsoft,
        username: "NewName".into(),
        uuid: uuid.hyphenated().to_string().to_uppercase(),
        cred_key: Some("auth:ms-duplicate".into()),
        ms_client_id: Some("new-client-id".into()),
        yggdrasil_api_url: None,
        skin_url: Some("https://textures.minecraft.net/texture/newskin".into()),
        updated_at: "2026-02-01T00:00:00Z".into(),
    };
    let relogin_creds = AuthCredentials::Microsoft {
        profile_id: uuid,
        username: "NewName".into(),
        access_token: RedactedSecret::new("rotated-access"),
        refresh_token: RedactedSecret::new("rotated-refresh"),
        expires_at: 200,
    };
    let saved_second = core
        .save_microsoft_login(relogin_account, &relogin_creds, true)
        .await
        .unwrap();
    assert_eq!(saved_second.id, "ms-orig");
    assert_eq!(saved_second.cred_key.as_deref(), Some("auth:ms-orig"));
    assert_eq!(saved_second.username, "NewName");

    let snapshot = core.config_snapshot().await;
    assert_eq!(snapshot.accounts.len(), 1);
    assert_eq!(snapshot.accounts[0].id, "ms-orig");
    assert_eq!(snapshot.accounts[0].username, "NewName");
    assert_eq!(snapshot.default_account_id.as_deref(), Some("ms-orig"));

    let stored = core
        .auth_store()
        .unwrap()
        .load("auth:ms-orig")
        .await
        .unwrap()
        .unwrap();
    let AuthCredentials::Microsoft {
        access_token,
        refresh_token,
        ..
    } = stored
    else {
        unreachable!()
    };
    assert_eq!(access_token.expose_secret(), "rotated-access");
    assert_eq!(refresh_token.expose_secret(), "rotated-refresh");
    assert!(core
        .auth_store()
        .unwrap()
        .load("auth:ms-duplicate")
        .await
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn config_update_persists_and_clears_ms_client_id_and_reports_auth_status() {
    let (_dir, core) = fixture();
    let dispatcher = crate::commands::CommandDispatcher::new(
        core.clone(),
        crate::commands::DispatchChannel::DesktopUi,
    );

    dispatcher
        .dispatch(
            crate::CallRequest {
                command: "config.update".into(),
                params: serde_json::json!({ "ms_client_id": "  custom-test-client-id  " }),
                confirm_token: None,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();

    let persisted = ConfigStore::new(&core.paths().unwrap().app_dir)
        .load()
        .unwrap();
    assert_eq!(
        persisted.ms_client_id.as_deref(),
        Some("custom-test-client-id")
    );
    assert_eq!(
        core.microsoft_auth_status().await,
        (true, "config", Some("custom-test-client-id".to_owned()))
    );
    assert_eq!(
        core.microsoft_provider_effective(None)
            .await
            .unwrap()
            .client_id()
            .unwrap(),
        "custom-test-client-id"
    );

    let list_val = dispatcher
        .dispatch(
            crate::CallRequest {
                command: "auth.list".into(),
                params: serde_json::json!({}),
                confirm_token: None,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(list_val["microsoft_auth"]["configured"], true);
    assert_eq!(list_val["microsoft_auth"]["source"], "config");
    assert_eq!(
        list_val["microsoft_auth"]["custom_client_id"],
        "custom-test-client-id"
    );

    dispatcher
        .dispatch(
            crate::CallRequest {
                command: "config.update".into(),
                params: serde_json::json!({ "ms_client_id": serde_json::Value::Null }),
                confirm_token: None,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();

    let cleared = ConfigStore::new(&core.paths().unwrap().app_dir)
        .load()
        .unwrap();
    assert!(cleared.ms_client_id.is_none());
    let (_, source, custom) = core.microsoft_auth_status().await;
    assert_ne!(source, "config");
    assert!(custom.is_none());
}

#[tokio::test]
async fn concurrent_save_microsoft_login_deduplicates_same_uuid_and_normalizes_return() {
    let (_dir, core) = fixture();
    let uuid = Uuid::new_v4();
    let make = |id: &str, name: &str| {
        let acc = AccountRecord {
            id: id.into(),
            kind: AccountKind::Microsoft,
            username: name.into(),
            uuid: uuid.simple().to_string(),
            cred_key: Some(format!("  auth:{id}  ")),
            ms_client_id: Some("  custom-cid  ".into()),
            yggdrasil_api_url: None,
            skin_url: None,
            updated_at: "2026-01-01T00:00:00Z".into(),
        };
        let creds = AuthCredentials::Microsoft {
            profile_id: uuid,
            username: name.into(),
            access_token: RedactedSecret::new(format!("tok-{id}")),
            refresh_token: RedactedSecret::new(format!("ref-{id}")),
            expires_at: 300,
        };
        (acc, creds)
    };
    let (a1, c1) = make("ms-race-1", "SteveOne");
    let (a2, c2) = make("ms-race-2", "SteveTwo");
    let (r1, r2) = tokio::join!(
        core.save_microsoft_login(a1, &c1, true),
        core.save_microsoft_login(a2, &c2, true),
    );
    let r1 = r1.unwrap();
    let r2 = r2.unwrap();
    assert_eq!(r1.id, r2.id);
    assert_eq!(r1.cred_key, r2.cred_key);
    assert_eq!(r1.ms_client_id.as_deref(), Some("custom-cid"));
    assert_eq!(r2.ms_client_id.as_deref(), Some("custom-cid"));
    assert!(!r1.cred_key.as_deref().unwrap().starts_with(' '));
    let snapshot = core.config_snapshot().await;
    assert_eq!(snapshot.accounts.len(), 1);
}

#[tokio::test]
async fn dropping_config_caller_after_disk_commit_finishes_live_update() {
    let (_dir, core) = fixture();
    let disk = ConfigStore::new(&core.paths().unwrap().app_dir);
    let reader = core.config.read().await;
    let before = reader.ai_enabled;
    let writer = core.clone();
    let commit = tokio::spawn(async move {
        writer
            .mutate_config(|cfg| {
                cfg.ai_enabled = !before;
                Ok(())
            })
            .await
    });
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while disk.load().unwrap().ai_enabled == before {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    commit.abort();
    let _ = commit.await;
    drop(reader);
    let _guard = core.config_commit_lock.lock().await;
    assert_eq!(core.config_snapshot().await.ai_enabled, !before);
}

#[tokio::test]
async fn startup_completes_account_cleanup_only_after_last_reference_is_removed() {
    let (_dir, core) = fixture();
    let (account, credentials) = microsoft_account("player");
    let paths = core.paths().unwrap().clone();
    core.save_account_with_credentials(account, &credentials, true)
        .await
        .unwrap();
    let intent = format!("{CLEANUP_PREFIX}auth:shared");
    core.db().unwrap().set_with_ttl(&intent, "", None).unwrap();
    drop(core);
    let core = AppCore::open(paths.clone()).unwrap();
    assert!(core
        .auth_store()
        .unwrap()
        .load("auth:shared")
        .await
        .unwrap()
        .is_some());
    assert!(core.db().unwrap().get(&intent).unwrap().is_none());
    core.db().unwrap().set_with_ttl(&intent, "", None).unwrap();
    core.mutate_config(|cfg| {
        cfg.accounts.clear();
        cfg.default_account_id = None;
        Ok(())
    })
    .await
    .unwrap();
    drop(core);
    let core = AppCore::open(paths).unwrap();
    assert!(core
        .auth_store()
        .unwrap()
        .load("auth:shared")
        .await
        .unwrap()
        .is_none());
    assert!(core.db().unwrap().get(&intent).unwrap().is_none());
}

#[tokio::test]
async fn vault_failure_during_remove_leaves_a_retryable_cleanup_intent() {
    let (_temp, core) = fixture();
    let (account, creds) = microsoft_account("player");
    core.save_account_with_credentials(account, &creds, true)
        .await
        .unwrap();
    let paths = core.paths().unwrap().clone();
    let original = paths.app_dir.join("credentials.enc");
    let saved = paths.app_dir.join("saved.vault");
    std::fs::rename(&original, &saved).unwrap();
    std::fs::create_dir(&original).unwrap();
    assert!(core.remove_account("player").await.is_err());
    assert!(core.config_snapshot().await.accounts.is_empty());
    assert!(core
        .db()
        .unwrap()
        .get(&format!("{CLEANUP_PREFIX}auth:shared"))
        .unwrap()
        .is_some());
    std::fs::remove_dir(&original).unwrap();
    std::fs::rename(saved, original).unwrap();
    drop(core);
    let core = AppCore::open(paths).unwrap();
    assert!(core
        .auth_store()
        .unwrap()
        .load("auth:shared")
        .await
        .unwrap()
        .is_none());
}
