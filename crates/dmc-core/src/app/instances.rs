//! Serialized global `config.toml` commit, zero-split-brain transport hot-reload, proxy redaction,
//! and single-instance-locked CRUD operations on `AppCore`.
//! 实例与全局配置编排：落盘前预构建全部 HTTP/Auth 客户端，落盘后无失败原子切换与能力广播。

use std::collections::BTreeMap;
use std::time::Duration;

use serde::Deserialize;

use crate::auth::auth_client_builder_for_network;
use crate::error::{DmcError, DmcResult};
use crate::events::{AppCapabilitiesEvent, UiSlotItem, TOPIC_APP_CAPABILITIES};
use crate::net::ProxyCredentials;
use crate::security::{CredentialVault, Redactor};
use crate::storage::InstanceListOutcome;
use crate::types::{AppConfig, InstanceConfig, NetworkSettings, RedactedSecret};

use super::AppCore;

impl AppCore {
    // ── Serialized Config, Transport Hot-Reload & Capabilities ───────────────

    pub async fn config_snapshot(&self) -> AppConfig {
        self.config.read().await.clone()
    }

    /// Atomically validates, persists, applies, and broadcasts `next` in serialized commit order.
    pub async fn replace_config(&self, next: AppConfig) -> DmcResult<()> {
        self.save_config(next).await
    }

    /// Pre-builds & validates all HTTP/DoH/Auth clients *before* persisting `config.toml`, then
    /// infallibly hot-swaps `NetClient`, `MultiSourceDownloader` concurrency, `MirrorRegistry`,
    /// and Auth clients, and broadcasts `TOPIC_APP_CAPABILITIES`.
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
    /// and broadcasts `TOPIC_APP_CAPABILITIES` under the serialized config commit lock.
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

        // Phase 1 (Pre-Persist): Pre-build ALL network & auth clients so 100% of failure modes
        // happen BEFORE writing `config.toml` to disk (zero post-save split-brain!).
        let (prepared_net, prepared_auth) = if let Some(p) = &self.persistent {
            let proxy_creds =
                load_proxy_credentials_async(&p.vault, &self.redactor, &candidate.network).await?;
            let prepared_net = self
                .net_client
                .prepare_network_rebuild(&candidate.network, proxy_creds.as_ref())?;

            let auth_pair = proxy_creds
                .as_ref()
                .map(|c| (c.username.as_str(), &c.password));
            let ms_builder = auth_client_builder_for_network(&candidate.network, auth_pair)?;
            let ygg_builder = auth_client_builder_for_network(&candidate.network, auth_pair)?;
            // Pre-flight verify exact auth client construction (`redirect(none)` + `timeout(30s)`).
            let _preflight_auth = auth_client_builder_for_network(&candidate.network, auth_pair)?
                .redirect(reqwest::redirect::Policy::none())
                .referer(false)
                .timeout(Duration::from_secs(30))
                .build()
                .map_err(|_| DmcError::network("无法初始化登录网络客户端。"))?;

            p.config_store.save_async(candidate.clone()).await?;
            (prepared_net, Some((proxy_creds, ms_builder, ygg_builder)))
        } else {
            let prepared_net = self
                .net_client
                .prepare_network_rebuild(&candidate.network, None)?;
            (prepared_net, None)
        };

        // Phase 2 (Post-Persist): Infallible in-memory commit & capabilities broadcast!
        {
            let mut guard = self.config.write().await;
            *guard = candidate.clone();
        }

        self.mirrors.apply_settings(&candidate.mirrors);
        if let Some((mid, en)) = mirror_override {
            self.mirrors.set_mirror_enabled(mid, en);
        }
        self.net_client.apply_network_rebuild(prepared_net);
        self.downloader
            .set_max_concurrency(candidate.network.max_concurrency);

        if let (Some(p), Some((proxy_creds, ms_builder, ygg_builder))) =
            (&self.persistent, prepared_auth)
        {
            *p.live_auth_network
                .write()
                .unwrap_or_else(|e| e.into_inner()) = (candidate.network.clone(), proxy_creds);
            if let Err(err) = p.microsoft_auth.set_http_client(ms_builder) {
                tracing::warn!(error = %err, "Unexpected Microsoft auth client swap error after preflight");
            }
            if let Err(err) = p.yggdrasil_auth.set_http_client(ygg_builder) {
                tracing::warn!(error = %err, "Unexpected Yggdrasil auth client swap error after preflight");
            }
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

    pub async fn save_instance(&self, config: &mut InstanceConfig) -> DmcResult<()> {
        self.persistent()?
            .instance_store
            .save_instance_atomic(config)
            .await
    }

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
