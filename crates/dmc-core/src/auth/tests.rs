//! Unit tests for offline UUIDs, `AuthManager` dispatch, `cred_key` normalization and client builder factory.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::Router;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use url::Url;
use uuid::Uuid;

use super::offline::{offline_uuid, OfflineAppearance};
use super::{AuthCredentialStore, AuthCredentials, AuthManager, OfflineAuthProvider};
use crate::error::{DmcResult, ErrorCode};
use crate::traits::AuthProvider;
use crate::types::{AccountKind, AccountRecord, InstanceAccountSpec, LaunchAuthTokens};

mod microsoft;
mod yggdrasil;

const PROFILE_UUID: &str = "5627dd98e6be3c21b8a8e92344183641";

#[derive(Default)]
pub(super) struct MockCredentials(Mutex<HashMap<String, AuthCredentials>>);

#[async_trait]
impl AuthCredentialStore for MockCredentials {
    async fn load(&self, key: &str) -> DmcResult<Option<AuthCredentials>> {
        Ok(self.0.lock().unwrap().get(key).cloned())
    }

    async fn save(&self, key: &str, credentials: &AuthCredentials) -> DmcResult<()> {
        self.0
            .lock()
            .unwrap()
            .insert(key.to_owned(), credentials.clone());
        Ok(())
    }
}

struct MockHttp {
    base: Url,
    task: JoinHandle<()>,
}

impl MockHttp {
    async fn start(router: Router) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let base = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self { base, task }
    }

    fn url(&self, path: &str) -> Url {
        self.base.join(path).unwrap()
    }
}

impl Drop for MockHttp {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[test]
fn offline_uuid_matches_java_utf8_and_multiblock_vectors() {
    for (name, expected) in [
        ("Steve".to_owned(), "5627dd98-e6be-3c21-b8a8-e92344183641"),
        ("Alex".to_owned(), "36532b5e-c442-3dbb-a24c-c7e55d0f979a"),
        (
            "测试玩家".to_owned(),
            "74fa8980-f334-35d2-ad59-af30e3c2f0cb",
        ),
        ("a".repeat(42), "92321c57-b849-3900-9694-38f9a15c8666"),
        ("a".repeat(80), "1ca08cb7-08c8-3e18-8cac-37d9213bf972"),
    ] {
        assert_eq!(offline_uuid(&name), Uuid::parse_str(expected).unwrap());
    }
    assert_ne!(offline_uuid("Steve"), offline_uuid("steve"));
}

#[tokio::test]
async fn offline_custom_uuid_appearance_and_legacy_launch() {
    let custom = Uuid::new_v4();
    let appearance = OfflineAppearance {
        skin_path: Some(PathBuf::from("local/skin.png")),
        cape_path: Some(PathBuf::from("local/cape.png")),
    };
    let offline = OfflineAuthProvider
        .create_account("Custom_Player", Some(custom), appearance.clone())
        .unwrap();
    assert_eq!(offline.appearance, appearance);
    assert_eq!(offline.account.skin_url.as_deref(), Some("local/skin.png"));

    let mut account = offline.account;
    let launch = OfflineAuthProvider
        .refresh_or_prepare_launch(&account, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(launch.username, "Custom_Player");
    assert_eq!(launch.uuid, custom.simple().to_string());
    assert_eq!(launch.access_token, "0");
    assert_eq!(launch.user_type, "legacy");
    assert!(launch.extra_jvm_args.is_empty());

    account.uuid.clear();
    let launch = OfflineAuthProvider
        .refresh_or_prepare_launch(&account, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(
        launch.uuid,
        offline_uuid("Custom_Player").simple().to_string()
    );
}

struct MarkerProvider(AccountKind, &'static str);

#[async_trait]
impl AuthProvider for MarkerProvider {
    fn kind(&self) -> AccountKind {
        self.0
    }

    async fn refresh_or_prepare_launch(
        &self,
        account: &AccountRecord,
        _cancel: CancellationToken,
    ) -> DmcResult<LaunchAuthTokens> {
        assert_eq!(account.kind, self.kind());
        Ok(LaunchAuthTokens {
            username: account.username.clone(),
            uuid: account.uuid.clone(),
            access_token: self.1.to_owned(),
            user_type: self.1.to_owned(),
            xuid: None,
            client_id: None,
            extra_jvm_args: Vec::new(),
        })
    }
}

#[tokio::test]
async fn manager_uses_instance_then_default_and_dispatches_each_kind() {
    let offline = OfflineAuthProvider
        .create_account("Local", None, OfflineAppearance::default())
        .unwrap()
        .account;
    let microsoft = AccountRecord {
        id: "ms-account".to_owned(),
        kind: AccountKind::Microsoft,
        username: "MicrosoftUser".to_owned(),
        ..offline.clone()
    };
    let yggdrasil = AccountRecord {
        id: "external-account".to_owned(),
        kind: AccountKind::Yggdrasil,
        username: "ExternalUser".to_owned(),
        ..offline.clone()
    };
    let accounts = [offline.clone(), microsoft.clone(), yggdrasil.clone()];
    let manager = AuthManager::new(
        Arc::new(MarkerProvider(AccountKind::Microsoft, "msa")),
        Arc::new(MarkerProvider(AccountKind::Yggdrasil, "mojang")),
    )
    .unwrap();
    for (selected, default, expected) in [
        ("", Some(offline.id.as_str()), "legacy"),
        ("   ", Some(microsoft.id.as_str()), "msa"),
        (yggdrasil.id.as_str(), Some(microsoft.id.as_str()), "mojang"),
        (microsoft.id.as_str(), None, "msa"),
    ] {
        let instance = InstanceAccountSpec {
            override_account_id: selected.to_owned(),
        };
        let tokens = manager
            .refresh_or_prepare_launch(&instance, default, &accounts, CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(tokens.user_type, expected);
    }
    let absent =
        AuthManager::resolve_account(&InstanceAccountSpec::default(), None, &accounts).unwrap_err();
    let unknown = AuthManager::resolve_account(
        &InstanceAccountSpec {
            override_account_id: "removed-id".to_owned(),
        },
        Some(&offline.id),
        &accounts,
    )
    .unwrap_err();
    assert_eq!(absent.code, ErrorCode::AuthFailed);
    assert_eq!(unknown.code, ErrorCode::AuthFailed);
}

#[test]
fn normalize_cred_key_and_network_client_builder_enforce_invariants() {
    let mut record = OfflineAuthProvider
        .create_account("TrimTest", None, OfflineAppearance::default())
        .unwrap()
        .account;
    record.cred_key = Some("  auth:acc_trim_01 \n".to_owned());
    // Control char '\n' rejected; pure spaces trimmed cleanly.
    assert!(super::normalize_account_cred_key(&mut record).is_err());

    record.cred_key = Some("  auth:acc_trim_01  ".to_owned());
    let canonical = super::normalize_account_cred_key(&mut record)
        .unwrap()
        .unwrap();
    assert_eq!(canonical, "auth:acc_trim_01");
    assert_eq!(record.cred_key.as_deref(), Some("auth:acc_trim_01"));

    let mut net = crate::types::NetworkSettings {
        proxy_kind: crate::types::ProxyKind::Http,
        proxy_host: Some("127.0.0.1".to_owned()),
        proxy_port: Some(7890),
        user_agent: "CustomLauncher".to_owned(),
        ..crate::types::NetworkSettings::default()
    };
    let secret = crate::types::RedactedSecret::new("p@ss");
    assert!(super::auth_client_builder_for_network(&net, Some(("alice", &secret))).is_ok());

    net.proxy_host = Some("alice:p@ss@127.0.0.1".to_owned());
    assert_eq!(
        super::auth_client_builder_for_network(&net, None)
            .unwrap_err()
            .code,
        ErrorCode::InvalidParams
    );
}
