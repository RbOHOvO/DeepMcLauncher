//! 隔离副本加载器准备与受桌面批准的 JVM 启动命令。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use dmc_core::commands::{DispatchChannel, L3ApprovalRequest, L3Decision};
use dmc_core::java::{detect_rosetta_status, ensure_rosetta_ready, HostPlatform};
use dmc_core::mc::clones::clone_root_for_instance;
use dmc_core::mc::loaders::{
    FabricLoader, ForgeLoader, NeoForgeLoader, QuiltLoader, FABRIC_META_BASE_URL,
    FORGE_MAVEN_BASE_URL, NEOFORGE_MAVEN_BASE_URL, QUILT_META_BASE_URL,
};
use dmc_core::mc::{SharedPool, VersionJson};
use dmc_core::net::BmclapiMirror;
use dmc_core::storage::InstanceStore;
use dmc_core::{
    AssetKind, CallRequest, DmcError, DmcResult, DownloadMirror, ErrorCode, GameSpec,
    InstanceConfig, JavaMode, LaunchRequest, LoaderInstallRequest, LoaderKind, LoaderProfilePatch,
    ModLoader, RuntimeSpec,
};
use serde_json::json;
use tokio_util::sync::CancellationToken;
use ulid::Ulid;

use super::{
    execute::{safe_target, Executed},
    BatchContext, ToolBatchScheduler,
};
use crate::diary::{now, DiaryEvent, FeedbackDecision};

/// 格式化副本 L3 审批目标摘要，显式展示脱敏后的自定义 `java_path` 与 `extra_jvm_args` 防盲签（`INV-03`）。
fn format_clone_l3_target(core: &dmc_core::AppCore, clone: &str, runtime: &RuntimeSpec) -> String {
    let java = if runtime.java_mode == JavaMode::Custom && !runtime.java_path.trim().is_empty() {
        runtime.java_path.as_str()
    } else {
        "<auto>"
    };
    let raw = format!(
        "{clone} (java_path={java}, extra_jvm_args={})",
        runtime.extra_jvm_args.join(" ")
    );
    safe_target(core, &raw)
}

fn validate_version_segment(value: &str) -> DmcResult<()> {
    let trimmed = value.trim();
    if trimmed.is_empty()
        || matches!(trimmed, "." | "..")
        || trimmed.starts_with('.')
        || trimmed.ends_with('.')
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'+'))
    {
        return Err(DmcError::invalid_params("无效的 Minecraft 或加载器版本号"));
    }
    Ok(())
}

fn loader_base_url(official: &str, use_bmclapi: bool) -> String {
    if use_bmclapi {
        BmclapiMirror::default()
            .rewrite_url(official, AssetKind::LoaderMeta)
            .unwrap_or_else(|| official.to_owned())
    } else {
        official.to_owned()
    }
}

fn build_loader(http: reqwest::Client, kind: LoaderKind, bmclapi: bool) -> Box<dyn ModLoader> {
    match kind {
        LoaderKind::Vanilla => unreachable!(),
        LoaderKind::Fabric => Box::new(FabricLoader::with_base_url(
            http,
            loader_base_url(FABRIC_META_BASE_URL, bmclapi),
            false,
        )),
        LoaderKind::Forge => Box::new(ForgeLoader::with_base_url(
            http,
            loader_base_url(FORGE_MAVEN_BASE_URL, bmclapi),
        )),
        LoaderKind::NeoForge => Box::new(NeoForgeLoader::with_base_url(
            http,
            loader_base_url(NEOFORGE_MAVEN_BASE_URL, bmclapi),
        )),
        LoaderKind::Quilt => Box::new(QuiltLoader::with_base_url(
            http,
            loader_base_url(QUILT_META_BASE_URL, bmclapi),
        )),
    }
}

impl ToolBatchScheduler {
    /// 启动按实际 JVM 配置通过审批的游戏。
    pub(super) async fn launch(
        &self,
        turn: &BatchContext<'_>,
        instance: &str,
        clone: Option<&str>,
    ) -> DmcResult<Executed> {
        let Some(clone) = clone else {
            let result = self
                .dispatcher
                .dispatch(
                    CallRequest {
                        command: "mc.launch".into(),
                        params: json!({"instance_id": instance}),
                        confirm_token: None,
                    },
                    turn.cancel.clone(),
                )
                .await?;
            return Executed::new(result, None);
        };
        let paths = self.core.paths()?;
        let _ = clone_root_for_instance(&paths.data_root, instance, clone)?;
        let store = InstanceStore::new(paths.clone(), Arc::clone(self.core.db()?))?;
        let (config, fingerprint) = store.load_clone_with_fingerprint(clone)?;
        if config.runtime.java_mode == JavaMode::Custom || !config.runtime.extra_jvm_args.is_empty()
        {
            let summary = format_clone_l3_target(&self.core, clone, &config.runtime);
            self.approve_clone_launch(turn, summary).await?;
        }
        let game = &config.game;
        validate_version_segment(&game.mc_version)?;
        let pool = SharedPool::from_data_root(&paths.data_root);
        let metadata = tokio::fs::read(pool.version_json_path(&game.mc_version)).await?;
        let version: VersionJson = serde_json::from_slice(&metadata)?;
        if version.id != game.mc_version || !pool.client_jar_path(&game.mc_version).is_file() {
            return Err(DmcError::not_found("共享池缺少匹配的版本清单或客户端 JAR"));
        }
        let java_path = self.clone_java(&config, &version, turn).await?;
        let patch = self
            .resolve_clone_loader_patch(game, &pool, &java_path, &turn.cancel)
            .await?;
        if store.load_clone_with_fingerprint(clone)?.1 != fingerprint {
            return Err(DmcError::instance_busy("副本启动配置在准备期间已变更"));
        }
        let req = LaunchRequest {
            instance_id: instance.to_owned(),
            clone_id: Some(clone.to_owned()),
            account_id_override: None,
            quick_play_server: None,
            force_multi_launch: false,
        };
        let handle = self
            .core
            .launch_instance(&req, &version, patch.as_ref(), turn.cancel.clone())
            .await?;
        Executed::new(handle, None)
    }

    async fn resolve_clone_loader_patch(
        &self,
        game: &GameSpec,
        pool: &SharedPool,
        java_path: &Path,
        cancel: &CancellationToken,
    ) -> DmcResult<Option<LoaderProfilePatch>> {
        if game.loader == LoaderKind::Vanilla {
            return Ok(None);
        }
        validate_version_segment(&game.loader_version)?;
        let req = LoaderInstallRequest {
            mc_version: game.mc_version.clone(),
            loader_version: game.loader_version.clone(),
            pool_dir: pool.pool_root().to_owned(),
            java_path: Some(java_path.to_owned()),
        };
        let mirrors = self.core.config_snapshot().await.mirrors;
        let http = self.core.net_client().current_http();
        if mirrors.bmclapi.enabled {
            match build_loader(http.clone(), game.loader, true)
                .install_profile(&req, cancel.clone())
                .await
            {
                Ok(patch) => return Ok(Some(patch)),
                Err(err) if err.code == ErrorCode::Cancelled || !mirrors.mojang.enabled => {
                    return Err(err);
                }
                Err(_) => {}
            }
        }
        build_loader(http, game.loader, false)
            .install_profile(&req, cancel.clone())
            .await
            .map(Some)
    }

    async fn clone_java(
        &self,
        config: &InstanceConfig,
        version: &VersionJson,
        turn: &BatchContext<'_>,
    ) -> DmcResult<PathBuf> {
        if config.runtime.java_mode == JavaMode::Custom
            && !config.runtime.java_path.trim().is_empty()
        {
            return Ok(PathBuf::from(&config.runtime.java_path));
        }
        let plan = tokio::select! {
            biased;
            () = turn.cancel.cancelled() => return Err(DmcError::cancelled("已取消 Java 匹配")),
            plan = self.core.match_java_for_mc(&config.game.mc_version,
                version.required_java_major(), version.java_component()) => plan?,
        };
        if plan.requires_rosetta {
            ensure_rosetta_ready(&plan, &detect_rosetta_status(HostPlatform::current()))?;
        }
        plan.existing_match
            .map(|runtime| runtime.path)
            .ok_or_else(|| DmcError::not_found("没有与副本匹配的已安装 Java"))
    }

    async fn approve_clone_launch(
        &self,
        turn: &BatchContext<'_>,
        target_summary: String,
    ) -> DmcResult<()> {
        let handler = self.l3.as_ref().ok_or_else(|| {
            DmcError::gui_not_connected("启动使用了自定义 Java 或 JVM 参数，请在桌面确认")
        })?;
        let request_id = format!("l3_{}", Ulid::new());
        let request = L3ApprovalRequest {
            channel: DispatchChannel::DesktopUi,
            command: "mc.launch".into(),
            target_summary,
            risk_summary: "使用自定义 Java 或 JVM 参数启动隔离副本".into(),
            fixed_timeout_secs: 60,
        };
        turn.diary
            .lock()
            .await
            .append(&DiaryEvent::FeedbackRequested {
                request_id: request_id.clone(),
                turn_id: turn.turn.to_owned(),
                card_kind: "l3_approval".into(),
                payload: json!({"target": request.target_summary, "risk": request.risk_summary}),
                created_at: now(),
            })?;
        let result = tokio::select! {
            biased;
            () = turn.cancel.cancelled() => Ok(FeedbackDecision::Cancelled),
            decision = tokio::time::timeout(Duration::from_secs(60), handler.request_approval(request)) => {
                match decision {
                    Ok(Ok(L3Decision::Approved)) => Ok(FeedbackDecision::Approved),
                    Ok(Ok(L3Decision::Denied)) => Ok(FeedbackDecision::Denied),
                    Ok(Ok(L3Decision::Timeout)) | Err(_) => Ok(FeedbackDecision::Timeout),
                    Ok(Err(err)) => Err(err),
                }
            }
        };
        let decision = result.as_ref().copied().unwrap_or(FeedbackDecision::Denied);
        turn.diary
            .lock()
            .await
            .append(&DiaryEvent::FeedbackResolved {
                request_id,
                turn_id: turn.turn.to_owned(),
                decision,
                selected_items: None,
                created_at: now(),
            })?;
        super::feedback::require_approval(result?)
    }
}
