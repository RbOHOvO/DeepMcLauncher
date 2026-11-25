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
use dmc_core::mc::{build_launch_command, LaunchBuildInput, SharedPool, VersionJson};
use dmc_core::storage::{validate_id, InstanceStore};
use dmc_core::{
    CallRequest, DmcError, DmcResult, InstanceConfig, JavaMode, LoaderInstallRequest, LoaderKind,
    ModLoader,
};
use serde_json::json;
use ulid::Ulid;

use super::{
    execute::{safe_target, Executed},
    BatchContext, ToolBatchScheduler,
};
use crate::diary::{now, DiaryEvent, FeedbackDecision};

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
        let store = InstanceStore::new(paths.clone(), Arc::clone(self.core.db()?))?;
        let (config, fingerprint) = store.load_clone_with_fingerprint(clone)?;
        if config.runtime.java_mode == JavaMode::Custom || !config.runtime.extra_jvm_args.is_empty()
        {
            self.approve_clone_launch(turn, clone).await?;
        }
        let game = &config.game;
        validate_id(&game.mc_version)?;
        let pool = SharedPool::from_data_root(&paths.data_root);
        let metadata = tokio::fs::read(pool.version_json_path(&game.mc_version)).await?;
        let version: VersionJson = serde_json::from_slice(&metadata)?;
        if version.id != game.mc_version || !pool.client_jar_path(&game.mc_version).is_file() {
            return Err(DmcError::not_found("共享池缺少匹配的版本清单或客户端 JAR"));
        }
        let http = self.core.net_client().current_http();
        let loader: Option<Box<dyn ModLoader>> = match game.loader {
            LoaderKind::Vanilla => None,
            LoaderKind::Fabric => Some(Box::new(FabricLoader::with_base_url(
                http,
                FABRIC_META_BASE_URL,
                false,
            ))),
            LoaderKind::Forge => Some(Box::new(ForgeLoader::with_base_url(
                http,
                FORGE_MAVEN_BASE_URL,
            ))),
            LoaderKind::NeoForge => Some(Box::new(NeoForgeLoader::with_base_url(
                http,
                NEOFORGE_MAVEN_BASE_URL,
            ))),
            LoaderKind::Quilt => Some(Box::new(QuiltLoader::with_base_url(
                http,
                QUILT_META_BASE_URL,
            ))),
        };
        let patch = if let Some(loader) = loader {
            validate_id(&game.loader_version)?;
            Some(
                loader
                    .install_profile(
                        &LoaderInstallRequest {
                            mc_version: game.mc_version.clone(),
                            loader_version: game.loader_version.clone(),
                            pool_dir: pool.pool_root().to_owned(),
                            java_path: None,
                        },
                        turn.cancel.clone(),
                    )
                    .await?,
            )
        } else {
            None
        };
        let root = clone_root_for_instance(&paths.data_root, instance, clone)?;
        let java_path = self.clone_java(&config, &version, turn).await?;
        let auth = self
            .core
            .prepare_launch_auth(
                instance,
                Some(&config.account.override_account_id),
                turn.cancel.clone(),
            )
            .await?;
        for arg in &auth.extra_jvm_args {
            if let Some(agent) = arg.strip_prefix("-javaagent:") {
                let jar = Path::new(agent.split('=').next().unwrap_or_default());
                if !jar
                    .metadata()
                    .is_ok_and(|meta| meta.is_file() && meta.len() != 0)
                {
                    return Err(DmcError::auth_failed("请先下载校验外置登录组件"));
                }
            }
        }
        let mut spec = build_launch_command(&LaunchBuildInput {
            instance: &config,
            game_dir: &root,
            is_clone: true,
            java_path,
            pool: &pool,
            version: &version,
            loader_patch: patch.as_ref(),
            auth: &auth,
            host: HostPlatform::current(),
            system_total_memory_mb: None,
            quick_play_override: None,
        })?;
        // 交给核心选择受信工作目录。命令保留原审批配置，避免重新读取并使用另一套 JVM 参数。
        spec.working_dir = PathBuf::new();
        if store.load_clone_with_fingerprint(clone)?.1 != fingerprint {
            return Err(DmcError::instance_busy("副本启动配置在准备期间已变更"));
        }
        if turn.cancel.is_cancelled() {
            return Err(DmcError::cancelled("副本尚未启动"));
        }
        let secrets = if auth.access_token.is_empty() || auth.access_token == "0" {
            Vec::new()
        } else {
            vec![auth.access_token.clone()]
        };
        let handle = self
            .core
            .launch_custom_command_for_instance(instance, Some(clone), &spec, secrets, false)
            .await?;
        Executed::new(handle, None)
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

    async fn approve_clone_launch(&self, turn: &BatchContext<'_>, clone: &str) -> DmcResult<()> {
        let handler = self.l3.as_ref().ok_or_else(|| {
            DmcError::gui_not_connected("启动使用了自定义 Java 或 JVM 参数，请在桌面确认")
        })?;
        let request_id = format!("l3_{}", Ulid::new());
        let request = L3ApprovalRequest {
            channel: DispatchChannel::DesktopUi,
            command: "mc.launch".into(),
            target_summary: safe_target(&self.core, clone),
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
