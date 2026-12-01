//! 全局配置提交、传输层热重载与单实例锁保护的 CRUD 编排。
//!
//! 严格按两阶段提交 `config.toml`：落盘前先预构建并验证全部 HTTP/DoH/Auth 客户端防脑裂，
//! 落盘后再执行无失败内存切换与 `app.capabilities` 广播。

use std::collections::BTreeMap;
use std::time::Duration;

use crate::auth::{auth_client_builder_for_network, normalize_proxy_cred_key};
use crate::error::{DmcError, DmcResult};
use crate::events::{AppCapabilitiesEvent, UiSlotItem, TOPIC_APP_CAPABILITIES};
use crate::storage::InstanceListOutcome;
use crate::types::{AppConfig, InstanceConfig};

#[path = "pending_cleanup.rs"]
mod pending_cleanup;
#[path = "proxy_creds.rs"]
mod proxy_creds;

pub(super) use proxy_creds::{load_proxy_credentials, load_proxy_credentials_async};

use super::AppCore;

impl AppCore {
    // ── 串行配置提交、网络热重载与能力快照 ────────────────────────────────────

    /// 读取当前内存中的全局配置快照（只读副本）。
    pub async fn config_snapshot(&self) -> AppConfig {
        self.with_config(Clone::clone).await
    }

    /// 仅读取所需字段。同步回调确保读锁不会跨异步操作持有。
    pub(crate) async fn with_config<T>(&self, read: impl FnOnce(&AppConfig) -> T) -> T {
        read(&*self.config.read().await)
    }

    /// 原子校验、持久化并热应用全新配置 `next`（`save_config` 的语义别名）。
    pub async fn replace_config(&self, next: AppConfig) -> DmcResult<()> {
        self.save_config(next).await
    }

    /// 落盘前预构建并验证全部 HTTP/DoH/Auth 客户端，落盘后再无失败热切 `NetClient`、
    /// 下载并发度、镜像表与认证客户端，并广播 `TOPIC_APP_CAPABILITIES`。
    pub async fn save_config(&self, next: AppConfig) -> DmcResult<()> {
        self.commit_config_mutation(
            move |cfg| {
                *cfg = next;
                Ok(())
            },
            None,
            true,
        )
        .await
        .map(drop)
    }

    /// 热开关指定下载镜像（`"bmclapi"` / `"mojang"`）：
    /// 持久化 `config.toml`，关闭时立即取消该镜像在途连接切回官方源，并广播能力快照。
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
            false,
        )
        .await
        .map(drop)
    }

    /// 在全局配置串行提交锁内增量修改配置，并返回这次提交的配置。
    pub async fn mutate_config(
        &self,
        mutate: impl FnOnce(&mut AppConfig) -> DmcResult<()>,
    ) -> DmcResult<AppConfig> {
        self.commit_config_mutation(mutate, None, false).await
    }

    /// 串行验证、保存并热应用配置变更。
    pub(super) async fn commit_config_mutation(
        &self,
        mutate: impl FnOnce(&mut AppConfig) -> DmcResult<()>,
        mirror_override: Option<(&str, bool)>,
        force_net_reload: bool,
    ) -> DmcResult<AppConfig> {
        // 全局配置串行提交锁，防止并发保存导致旧配置覆盖新配置或与磁盘乱序。
        let commit_guard = self.config_commit_lock.clone().lock_owned().await;

        let mut candidate = self.config.read().await.clone();
        mutate(&mut candidate)?;
        let core = self.clone();
        let mirror = mirror_override.map(|(id, enabled)| (id.to_owned(), enabled));
        tokio::spawn(async move {
            let _guard = commit_guard;
            core.commit_config_candidate(
                candidate,
                mirror.as_ref().map(|(id, enabled)| (id.as_str(), *enabled)),
                force_net_reload,
            )
            .await
        })
        .await
        .map_err(|err| DmcError::internal(format!("Config commit task failed: {err}")))?
    }

    /// 调用方持全局配置提交锁时保存并热应用已构建的配置。
    pub(super) async fn commit_config_candidate(
        &self,
        mut candidate: AppConfig,
        mirror_override: Option<(&str, bool)>,
        force_net_reload: bool,
    ) -> DmcResult<AppConfig> {
        let net_changed = {
            let current = self.config.read().await;
            if let Some(key) = &mut candidate.network.proxy_cred_key {
                if current.network.proxy_cred_key.as_deref() != Some(key.as_str()) {
                    *key = normalize_proxy_cred_key(key)?.to_owned();
                }
            }
            force_net_reload || current.network != candidate.network
        };
        candidate.validate()?;

        // 阶段一（落盘前预构建）：仅在网络配置变更或强制重载时预构建代理与 HTTP/Auth 客户端，
        // 避免 UI/账号/镜像变更触发无谓的凭据解密与热连接池销毁，同时确保可失败分支先于写盘拦截。
        let (prepared_net, prepared_auth) = if net_changed {
            if let Some(p) = &self.persistent {
                let proxy_creds =
                    load_proxy_credentials_async(&p.vault, &self.redactor, &candidate.network)
                        .await?;
                let prepared_net = self
                    .net_client
                    .prepare_network_rebuild(&candidate.network, proxy_creds.as_ref())?;
                let auth_pair = proxy_creds
                    .as_ref()
                    .map(|c| (c.username.as_str(), &c.password));
                let ms_builder = auth_client_builder_for_network(&candidate.network, auth_pair)?;
                let ygg_builder = auth_client_builder_for_network(&candidate.network, auth_pair)?;
                let _preflight_auth =
                    auth_client_builder_for_network(&candidate.network, auth_pair)?
                        .redirect(reqwest::redirect::Policy::none())
                        .referer(false)
                        .timeout(Duration::from_secs(30))
                        .build()
                        .map_err(|_| DmcError::network("无法初始化登录网络客户端。"))?;
                p.config_store.save_async(candidate.clone()).await?;
                (
                    Some(prepared_net),
                    Some((proxy_creds, ms_builder, ygg_builder)),
                )
            } else {
                let prepared_net = self
                    .net_client
                    .prepare_network_rebuild(&candidate.network, None)?;
                (Some(prepared_net), None)
            }
        } else {
            if let Some(p) = &self.persistent {
                p.config_store.save_async(candidate.clone()).await?;
            }
            (None, None)
        };

        // 阶段二（落盘后提交）：磁盘已原子生效，以下全部内存态切换与能力广播均不返回业务错误。
        let mirrors_changed = {
            let mut guard = self.config.write().await;
            let changed = guard.mirrors != candidate.mirrors;
            *guard = candidate.clone();
            changed
        };

        if mirrors_changed || mirror_override.is_some() {
            self.mirrors.apply_settings(&candidate.mirrors);
            if let Some((mid, en)) = mirror_override {
                self.mirrors.set_mirror_enabled(mid, en);
            }
        }
        if net_changed || mirrors_changed || mirror_override.is_some() {
            self.meta_cache.invalidate_mirror_and_network(self.db_opt());
        }
        if let Some(prepared_net) = prepared_net {
            self.net_client.apply_network_rebuild(prepared_net);
            self.downloader
                .set_max_concurrency(candidate.network.max_concurrency);
        }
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
        self.events
            .publish_typed(crate::events::TOPIC_CONFIG_CHANGED, &serde_json::json!({}));
        Ok(candidate)
    }

    /// 生成当前功能开关与前端 UI Slot 能力快照（供桌面端初始化与 CLI 状态查询）。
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

    // ── 实例 CRUD（单实例写锁 + `mutation_rev` + SHA-256 指纹保护）──────────────

    /// 创建新正式实例目录并原子写入初始 `instance.toml`。
    pub async fn create_instance(&self, config: &InstanceConfig) -> DmcResult<()> {
        self.persistent()?
            .instance_store
            .create_instance(config)
            .await
    }

    pub(crate) async fn create_instance_for_import(
        &self,
        config: &InstanceConfig,
    ) -> DmcResult<crate::storage::instances::InstanceIdentity> {
        self.persistent()?
            .instance_store
            .create_instance_with_identity(config)
            .await
    }

    /// 扫描 `<DataRoot>/instances/` 返回全部正常可读的实例配置列表。
    pub fn list_instances(&self) -> DmcResult<Vec<InstanceConfig>> {
        self.persistent()?.instance_store.list_instances()
    }

    /// 扫描实例目录并同时返回损坏或待恢复实例的诊断清单（避免单个坏文件拖垮整列表）。
    pub fn list_instances_with_diagnostics(&self) -> DmcResult<InstanceListOutcome> {
        self.persistent()?
            .instance_store
            .list_instances_with_diagnostics()
    }

    /// 读取单个正式实例的 `instance.toml` 真值配置。
    pub fn load_instance(&self, id: &str) -> DmcResult<InstanceConfig> {
        self.persistent()?.instance_store.load_instance(id)
    }

    /// 在阻塞池异步读取单个正式实例配置，避免阻塞 Tokio 工作线程。
    pub(crate) async fn load_instance_async(&self, id: &str) -> DmcResult<InstanceConfig> {
        let (store, id) = (self.persistent()?.instance_store.clone(), id.to_owned());
        super::m2_content::m2_blocking(move || store.load_instance(&id)).await
    }

    /// 读取单个正式实例配置及其原始 `instance.toml` 内容的 SHA-256 指纹（用于乐观锁 CAS）。
    pub fn load_instance_with_fingerprint(&self, id: &str) -> DmcResult<(InstanceConfig, String)> {
        self.persistent()?
            .instance_store
            .load_instance_with_fingerprint(id)
    }

    /// 在阻塞池异步读取单个正式实例配置与原始 TOML SHA-256 指纹。
    pub(crate) async fn load_instance_with_fingerprint_async(
        &self,
        id: &str,
    ) -> DmcResult<(InstanceConfig, String)> {
        let (store, id) = (self.persistent()?.instance_store.clone(), id.to_owned());
        super::m2_content::m2_blocking(move || store.load_instance_with_fingerprint(&id)).await
    }

    /// 在单实例写锁内原子保存 `instance.toml` 并自动递增 `mutation_rev`。
    pub async fn save_instance(&self, config: &mut InstanceConfig) -> DmcResult<()> {
        let res = self
            .persistent()?
            .instance_store
            .save_instance_atomic(config)
            .await;
        self.meta_cache.invalidate_inspection(&config.id);
        res
    }

    /// 在实例写锁内绑定正式目录并读取配置与指纹。
    pub(crate) fn bind_instance(
        &self,
        id: &str,
    ) -> DmcResult<(crate::storage::dir_handle::BoundDir, InstanceConfig, String)> {
        self.persistent()?.instance_store.bind_instance(id)
    }

    /// 在单实例写锁内先校验期望的原始 TOML 指纹再原子保存，返回写后新 SHA-256。
    pub async fn save_instance_with_fingerprint(
        &self,
        config: &mut InstanceConfig,
        expected_toml_sha256: Option<&str>,
    ) -> DmcResult<String> {
        let res = self
            .persistent()?
            .instance_store
            .save_instance_with_fingerprint(config, expected_toml_sha256)
            .await;
        self.meta_cache.invalidate_inspection(&config.id);
        res
    }

    /// 根据 `.dmc/pending_op.json` 恢复被中断的 `instance.toml` 写操作（有实际恢复返回 `true`）。
    pub async fn recover_instance_config(&self, id: &str) -> DmcResult<bool> {
        let res = self
            .persistent()?
            .instance_store
            .recover_instance_config(id)
            .await;
        self.meta_cache.invalidate_inspection(id);
        res
    }

    pub(crate) fn capture_instance_identity(
        &self,
        id: &str,
    ) -> DmcResult<crate::storage::instances::InstanceIdentity> {
        self.persistent()?.instance_store.capture_identity(id)
    }

    pub(crate) async fn delete_instance_checked(
        &self,
        id: &str,
        expected: &crate::storage::instances::InstanceIdentity,
    ) -> DmcResult<()> {
        let result = self
            .persistent()?
            .instance_store
            .delete_instance_checked(id, expected)
            .await;
        self.meta_cache.invalidate_inspection(id);
        result
    }

    /// 不可逆删除正式实例目录；调用方**必须**先完成桌面端内真人类 L3 60 秒红框审批（INV-03）。
    pub async fn delete_instance_after_approval(&self, id: &str) -> DmcResult<()> {
        let res = self
            .persistent()?
            .instance_store
            .delete_instance_dir(id)
            .await;
        self.meta_cache.invalidate_inspection(id);
        res
    }
}
