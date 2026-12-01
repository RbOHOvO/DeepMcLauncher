//! 隔离副本加载器准备与受桌面批准的 JVM 启动命令。

mod loader;

use loader::validate_version_segment;
use std::path::PathBuf;
use std::sync::Arc;

use dmc_core::commands::{DispatchChannel, L3ApprovalRequest, L3Decision};
use dmc_core::java::{detect_rosetta_status, ensure_rosetta_ready, HostPlatform};
use dmc_core::mc::clones::clone_root_for_instance;
use dmc_core::mc::{SharedPool, VersionJson};
use dmc_core::storage::InstanceStore;
use dmc_core::{
    CallRequest, DmcError, DmcResult, InstanceConfig, JavaMode, LaunchRequest, RuntimeSpec,
};
use serde_json::json;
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
            return Ok(Executed::from_value(result, None));
        };
        let paths = self.core.paths()?;
        let (config, fingerprint) = self.load_launch_config(instance, clone).await?;
        if config.runtime.java_mode == JavaMode::Custom || !config.runtime.extra_jvm_args.is_empty()
        {
            let summary = format_clone_l3_target(&self.core, clone, &config.runtime);
            self.approve_clone_launch(turn, summary).await?;
        }
        let game = &config.game;
        let pool = SharedPool::from_data_root(&paths.data_root);
        let version = shared_version(&pool, &game.mc_version).await?;
        let java_path = self.clone_java(&config, &version, turn).await?;
        let patch = self
            .resolve_clone_loader_patch(game, &pool, &java_path, &turn.cancel)
            .await?;
        let req = LaunchRequest {
            instance_id: instance.to_owned(),
            clone_id: Some(clone.to_owned()),
            account_id_override: None,
            quick_play_server: None,
            quick_play_singleplayer: None,
            force_multi_launch: false,
        };
        let handle = self
            .core
            .launch_instance_with_expected_fingerprint(
                &req,
                &version,
                patch.as_ref(),
                Some(&fingerprint),
                turn.cancel.clone(),
            )
            .await?;
        Executed::new(handle, None)
    }

    async fn load_launch_config(
        &self,
        instance: &str,
        clone: &str,
    ) -> DmcResult<(InstanceConfig, String)> {
        let core = Arc::clone(&self.core);
        let instance_id = instance.to_owned();
        let clone_id = clone.to_owned();
        crate::blocking::run(move || {
            let paths = core.paths()?;
            let _ = clone_root_for_instance(&paths.data_root, &instance_id, &clone_id)?;
            let store = InstanceStore::new(paths.clone(), Arc::clone(core.db()?))?;
            store.load_clone_with_fingerprint(&clone_id)
        })
        .await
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
            let status =
                crate::blocking::run(move || Ok(detect_rosetta_status(HostPlatform::current())))
                    .await?;
            ensure_rosetta_ready(&plan, &status)?;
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
            channel: DispatchChannel::AiAgent,
            origin_session_id: Some(safe_target(&self.core, turn.session)),
            origin_turn_id: Some(safe_target(&self.core, turn.turn)),
            require_typed_confirmation: false,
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
            decision = tokio::time::timeout(request.safety_timeout(), handler.request_approval(request)) => {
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

async fn shared_version(pool: &SharedPool, mc_version: &str) -> DmcResult<VersionJson> {
    validate_version_segment(mc_version)?;
    let metadata = tokio::fs::read(pool.version_json_path(mc_version)?).await?;
    let version: VersionJson = serde_json::from_slice(&metadata)?;
    let jar_ok = tokio::fs::metadata(pool.client_jar_path(mc_version)?)
        .await
        .is_ok_and(|meta| meta.is_file());
    if version.id != mc_version || !jar_ok {
        return Err(DmcError::not_found("共享池缺少匹配的版本清单或客户端 JAR"));
    }
    Ok(version)
}
