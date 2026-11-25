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
