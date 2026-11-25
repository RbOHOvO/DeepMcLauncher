//! Serialized global `config.toml` commit, mirror hot-toggling, proxy credential redaction,
//! and single-instance-locked CRUD operations on `AppCore`.
//! 实例与全局配置编排：串行化配置落盘/热切换/广播，双字段注册代理凭据脱敏，提供带指纹与诊断的实例读写。

use std::collections::BTreeMap;

use serde::Deserialize;

use crate::auth::auth_client_builder_for_network;
use crate::error::{DmcError, DmcResult};
use crate::events::{AppCapabilitiesEvent, UiSlotItem, TOPIC_APP_CAPABILITIES};
use crate::net::{DohConfig, NetClient, ProxyCredentials};
use crate::security::{CredentialVault, Redactor};
use crate::storage::InstanceListOutcome;
use crate::types::{AppConfig, InstanceConfig, NetworkSettings, RedactedSecret};

use super::AppCore;

impl AppCore {
    // ── Serialized Config, Mirrors & Capabilities (A14, A15, A16, A17) ───────

    pub async fn config_snapshot(&self) -> AppConfig {
        self.config.read().await.clone()
    }

    /// Atomically validates, persists, applies, and broadcasts `next` in serialized commit order.
    pub async fn replace_config(&self, next: AppConfig) -> DmcResult<()> {
        self.save_config(next).await
    }

    /// Validates `next` (rejecting plaintext proxy userinfo and out-of-range `max_concurrency`),
    /// persists to `config.toml` on Tokio's blocking pool, updates mirrors/network/auth clients,
    /// and broadcasts `TOPIC_APP_CAPABILITIES` in serialized order.
    pub async fn save_config(&self, next: AppConfig) -> DmcResult<()> {
        self.commit_config_mutation(
            move |cfg| {
                *cfg = next;
                Ok(())
            },
            None,
        )
        .await
    }

    /// Hot-toggles a download mirror (`"bmclapi"` / `"mojang"`):
    /// atomically persists `config.toml`, cancels in-flight connections on that mirror when disabled,
    /// and broadcasts `TOPIC_APP_CAPABILITIES` under the serialized config commit lock (A14).
    pub async fn set_mirror_enabled(&self, mirror_id: &str, enabled: bool) -> DmcResult<()> {
        if self.mirrors.mirror_cancel_token(mirror_id).is_none() {
            return Err(DmcError::not_found(format!(
                "download mirror '{mirror_id}' is not registered"
            )));
        }

        let target_id = mirror_id.to_owned();
        self.commit_config_mutation(
            move |cfg| {
                match target_id.as_str() {
                    "bmclapi" => cfg.mirrors.bmclapi.enabled = enabled,
                    "mojang" => cfg.mirrors.mojang.enabled = enabled,
                    _ => {}
                }
                Ok(())
            },
            Some((mirror_id, enabled)),
        )
        .await
    }

    pub(super) async fn commit_config_mutation(
        &self,
        mutate: impl FnOnce(&mut AppConfig) -> DmcResult<()>,
        mirror_override: Option<(&str, bool)>,
    ) -> DmcResult<()> {
        let _commit_guard = self.config_commit_lock.lock().await;

        let mut candidate = self.config.read().await.clone();
        mutate(&mut candidate)?;
        candidate.validate()?;

        let prepared_auth_builders = if let Some(p) = &self.persistent {
            let proxy_creds =
                load_proxy_credentials_async(&p.vault, &self.redactor, &candidate.network).await?;
            // Validate full proxy & transport construction BEFORE touching `config.toml` (A15).
            let _validated_net = NetClient::new(&candidate.network, proxy_creds.as_ref())?;
            let auth_pair = proxy_creds
                .as_ref()
                .map(|c| (c.username.as_str(), &c.password));
            let ms_builder = auth_client_builder_for_network(&candidate.network, auth_pair)?;
            let ygg_builder = auth_client_builder_for_network(&candidate.network, auth_pair)?;

            p.config_store.save_async(candidate.clone()).await?;
            Some((ms_builder, ygg_builder))
        } else {
            let _validated_net = NetClient::new(&candidate.network, None)?;
            None
        };

        {
            let mut guard = self.config.write().await;
            *guard = candidate.clone();
        }

        self.mirrors.apply_settings(&candidate.mirrors);
        if let Some((mid, en)) = mirror_override {
            self.mirrors.set_mirror_enabled(mid, en);
        }
        self.net_client
            .limiter()
            .set_limit_bytes_per_sec(candidate.network.speed_limit_bytes_per_sec);
        self.net_client
            .set_doh_config(DohConfig::from_network_settings(&candidate.network));

        if let (Some(p), Some((ms_builder, ygg_builder))) =
            (&self.persistent, prepared_auth_builders)
        {
            p.microsoft_auth.set_http_client(ms_builder)?;
            p.yggdrasil_auth.set_http_client(ygg_builder)?;
        }

        let caps = Self::build_capabilities(&candidate);
        self.events.publish_typed(TOPIC_APP_CAPABILITIES, &caps);
        Ok(())
    }

    pub async fn capabilities_snapshot(&self) -> AppCapabilitiesEvent {
        let cfg = self.config.read().await;
        Self::build_capabilities(&cfg)
    }

    fn build_capabilities(cfg: &AppConfig) -> AppCapabilitiesEvent {
        let mut features = BTreeMap::new();
        features.insert("ai_workbench".to_string(), cfg.ai_enabled);
        features.insert("bmclapi_mirror".to_string(), cfg.mirrors.bmclapi.enabled);
        features.insert("mojang_mirror".to_string(), cfg.mirrors.mojang.enabled);
        features.insert("doh".to_string(), cfg.network.doh_enabled);

        let mut ui_slots = Vec::new();
        if cfg.ai_enabled {
            ui_slots.push(UiSlotItem {
                slot: "topbar.right".to_string(),
                widget_id: "ai.drawer_toggle".to_string(),
                order: 10,
            });
        }

        AppCapabilitiesEvent { features, ui_slots }
    }

    // ── Instance Operations (Single-Instance Lock + mutation_rev + SHA-256) ──

    pub async fn create_instance(&self, config: &InstanceConfig) -> DmcResult<()> {
        self.persistent()?
            .instance_store
            .create_instance(config)
            .await
    }

    pub fn list_instances(&self) -> DmcResult<Vec<InstanceConfig>> {
        self.persistent()?.instance_store.list_instances()
    }

    pub fn list_instances_with_diagnostics(&self) -> DmcResult<InstanceListOutcome> {
        self.persistent()?
            .instance_store
            .list_instances_with_diagnostics()
    }

    pub fn load_instance(&self, id: &str) -> DmcResult<InstanceConfig> {
        self.persistent()?.instance_store.load_instance(id)
    }

    pub fn load_instance_with_fingerprint(&self, id: &str) -> DmcResult<(InstanceConfig, String)> {
        self.persistent()?
            .instance_store
            .load_instance_with_fingerprint(id)
    }

    /// Saves `instance.toml` under `InstanceLockManager::acquire_for_write(id, &db)`:
    /// rejects writes with `INSTANCE_BUSY` while any live or unverified `STARTING` process exists,
    /// verifies optimistic `mutation_rev`, writes pre-snapshot + `pending_op.json`, and increments `mutation_rev`.
    pub async fn save_instance(&self, config: &mut InstanceConfig) -> DmcResult<()> {
        self.persistent()?
            .instance_store
            .save_instance_atomic(config)
            .await
    }

    /// Saves `instance.toml` while verifying both `mutation_rev` and optional baseline raw TOML SHA-256 (A9).
    pub async fn save_instance_with_fingerprint(
        &self,
        config: &mut InstanceConfig,
        expected_toml_sha256: Option<&str>,
    ) -> DmcResult<String> {
        self.persistent()?
            .instance_store
            .save_instance_with_fingerprint(config, expected_toml_sha256)
            .await
    }

    pub async fn recover_instance_config(&self, id: &str) -> DmcResult<bool> {
        self.persistent()?
            .instance_store
            .recover_instance_config(id)
            .await
    }

    /// Destructive deletion primitive; caller MUST enforce desktop L3 human approval beforehand.
    pub async fn delete_instance_after_approval(&self, id: &str) -> DmcResult<()> {
        self.persistent()?
            .instance_store
            .delete_instance_dir(id)
            .await
    }
}

pub(super) fn load_proxy_credentials(
    vault: &CredentialVault,
    redactor: &Redactor,
    settings: &NetworkSettings,
) -> DmcResult<Option<ProxyCredentials>> {
    let Some(key) = settings
        .proxy_cred_key
        .as_deref()
        .map(str::trim)
        .filter(|k| !k.is_empty())
    else {
        return Ok(None);
    };

    let bundle = vault.get_many([
        format!("{key}:username"),
        format!("{key}:password"),
        key.to_string(),
    ])?;
    parse_proxy_bundle(key, &bundle, redactor)
}

pub(super) async fn load_proxy_credentials_async(
    vault: &CredentialVault,
    redactor: &Redactor,
    settings: &NetworkSettings,
) -> DmcResult<Option<ProxyCredentials>> {
    let Some(key) = settings
        .proxy_cred_key
        .as_deref()
        .map(str::trim)
        .filter(|k| !k.is_empty())
    else {
        return Ok(None);
    };

    let bundle = vault
        .get_many_async(vec![
            format!("{key}:username"),
            format!("{key}:password"),
            key.to_string(),
        ])
        .await?;
    parse_proxy_bundle(key, &bundle, redactor)
}

fn parse_proxy_bundle(
    key: &str,
    bundle: &BTreeMap<String, RedactedSecret>,
    redactor: &Redactor,
) -> DmcResult<Option<ProxyCredentials>> {
    let user_key = format!("{key}:username");
    let pass_key = format!("{key}:password");

    if let (Some(u), Some(p)) = (bundle.get(&user_key), bundle.get(&pass_key)) {
        // A23: Register both proxy username and password in a single batch!
        redactor.register_batch(&[
            ("proxy_user", u.expose_secret()),
            ("proxy_auth", p.expose_secret()),
        ]);
        return Ok(Some(ProxyCredentials::new(
            u.expose_secret(),
            p.expose_secret(),
        )));
    }

    if let Some(raw) = bundle.get(key) {
        #[derive(Deserialize)]
        struct RawProxyCreds {
            username: String,
            password: String,
        }
        if let Ok(parsed) = serde_json::from_str::<RawProxyCreds>(raw.expose_secret()) {
            redactor.register_batch(&[
                ("proxy_user", &parsed.username),
                ("proxy_auth", &parsed.password),
            ]);
            return Ok(Some(ProxyCredentials::new(
                parsed.username,
                parsed.password,
            )));
        }
        if let Some((user, pass)) = raw.expose_secret().split_once(':') {
            redactor.register_batch(&[("proxy_user", user), ("proxy_auth", pass)]);
            return Ok(Some(ProxyCredentials::new(user, pass)));
        }
    }

    Ok(None)
}
