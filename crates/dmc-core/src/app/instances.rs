//! Instance CRUD under single-instance write locks, global config persistence, hot mirror toggling,
//! and capability snapshot broadcasting on `AppCore`.
//! 实例管理与全局配置：负责 `instance.toml` 锁保护读写、镜像热切换（瞬时断连切源）与能力广播。

use std::collections::BTreeMap;

use serde::Deserialize;

use crate::error::{DmcError, DmcResult};
use crate::events::{AppCapabilitiesEvent, UiSlotItem, TOPIC_APP_CAPABILITIES};
use crate::net::{DohConfig, ProxyCredentials};
use crate::security::{CredentialVault, Redactor};
use crate::types::{AppConfig, InstanceConfig, NetworkSettings};

use super::AppCore;

impl AppCore {
    // ── Config, Mirrors & Capabilities ───────────────────────────────────────

    pub async fn config_snapshot(&self) -> AppConfig {
        self.config.read().await.clone()
    }

    pub async fn replace_config(&self, next: AppConfig) {
        let caps = Self::build_capabilities(&next);
        self.mirrors.apply_settings(&next.mirrors);
        self.net_client
            .limiter()
            .set_limit_bytes_per_sec(next.network.speed_limit_bytes_per_sec);
        self.net_client
            .set_doh_config(DohConfig::from_network_settings(&next.network));
        {
            let mut guard = self.config.write().await;
            if let Some(p) = &self.persistent {
                let _ = p.config_store.save(&next);
            }
            *guard = next;
        }
        self.events.publish_typed(TOPIC_APP_CAPABILITIES, &caps);
    }

    /// Persists `next` to `config.toml`, applies mirror/network updates, and broadcasts capabilities.
    pub async fn save_config(&self, next: AppConfig) -> DmcResult<()> {
        let caps = Self::build_capabilities(&next);
        {
            let mut guard = self.config.write().await;
            if let Some(p) = &self.persistent {
                p.config_store.save(&next)?;
            }
            self.mirrors.apply_settings(&next.mirrors);
            self.net_client
                .limiter()
                .set_limit_bytes_per_sec(next.network.speed_limit_bytes_per_sec);
            self.net_client
                .set_doh_config(DohConfig::from_network_settings(&next.network));
            *guard = next;
        }
        self.events.publish_typed(TOPIC_APP_CAPABILITIES, &caps);
        Ok(())
    }

    /// Hot-toggles a download mirror (`"bmclapi"` / `"mojang"`):
    /// updates `config.toml`, immediately cancels that mirror's in-flight connections when disabled,
    /// and broadcasts `TOPIC_APP_CAPABILITIES`.
    pub async fn set_mirror_enabled(&self, mirror_id: &str, enabled: bool) -> DmcResult<()> {
        if self.mirrors.mirror_cancel_token(mirror_id).is_none() {
            return Err(DmcError::not_found(format!(
                "download mirror '{mirror_id}' is not registered"
            )));
        }

        let caps = {
            let mut guard = self.config.write().await;
            let mut next = guard.clone();
            match mirror_id {
                "bmclapi" => next.mirrors.bmclapi.enabled = enabled,
                "mojang" => next.mirrors.mojang.enabled = enabled,
                _ => {}
            }
            if let Some(p) = &self.persistent {
                p.config_store.save(&next)?;
            }
            let caps = Self::build_capabilities(&next);
            *guard = next;
            caps
        };

        self.mirrors.set_mirror_enabled(mirror_id, enabled);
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

    // ── Instance Operations (Single-Instance Lock + mutation_rev) ────────────

    pub async fn create_instance(&self, config: &InstanceConfig) -> DmcResult<()> {
        self.persistent()?
            .instance_store
            .create_instance(config)
            .await
    }

    pub fn list_instances(&self) -> DmcResult<Vec<InstanceConfig>> {
        self.persistent()?.instance_store.list_instances()
    }

    pub fn load_instance(&self, id: &str) -> DmcResult<InstanceConfig> {
        self.persistent()?.instance_store.load_instance(id)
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

    if let (Some(u), Some(p)) = (
        vault.get(&format!("{key}:username"))?,
        vault.get(&format!("{key}:password"))?,
    ) {
        redactor.register("proxy_auth", p.expose_secret());
        return Ok(Some(ProxyCredentials::new(
            u.expose_secret(),
            p.expose_secret(),
        )));
    }

    if let Some(raw) = vault.get(key)? {
        #[derive(Deserialize)]
        struct RawProxyCreds {
            username: String,
            password: String,
        }
        if let Ok(parsed) = serde_json::from_str::<RawProxyCreds>(raw.expose_secret()) {
            redactor.register("proxy_auth", &parsed.password);
            return Ok(Some(ProxyCredentials::new(
                parsed.username,
                parsed.password,
            )));
        }
        if let Some((user, pass)) = raw.expose_secret().split_once(':') {
            redactor.register("proxy_auth", pass);
            return Ok(Some(ProxyCredentials::new(user, pass)));
        }
    }

    Ok(None)
}
