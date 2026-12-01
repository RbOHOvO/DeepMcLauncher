//! 受信实例/副本启动编排、分域锁隔离与带重对账的停机等待。
//!
//! 守住核心安全边界：正式实例与隔离副本分锁互不干扰，正式实例启动与改写共用同一把单实例锁，
//! 锁内拦截未完成的 `.dmc/pending_op.json`、校验配置乐观锁指纹，并先落盘 `STARTING` 再拉起进程。

use std::borrow::Cow;
use std::future::Future;

use tokio_util::sync::CancellationToken;

use crate::error::{DmcError, DmcResult, ErrorCode};
use crate::events::LaunchStage;
use crate::java::platform::cached_total_memory_mb;
use crate::java::HostPlatform;
use crate::mc::launcher::{build_launch_command_with_natives_dir, new_run_id};
use crate::mc::{LaunchBuildInput, LaunchCommandSpec, SharedPool, VersionJson};
use crate::storage::validate_id;
use crate::types::{LaunchHandle, LaunchRequest, LoaderProfilePatch};

use super::{AppCore, PersistentState};
use target::{recover_saves_before_launch, resolve_trusted_target_async};

#[path = "launch_target.rs"]
mod target;

#[path = "launch_trial.rs"]
mod trial;

impl AppCore {
    /// 在单实例/单副本锁保护下为指定实例或已登记副本拉起自定义命令：
    /// 强制执行 `require_no_pending_op` 拦截半残状态，并将 `working_dir` 严格约束在受信目标目录内。
    pub async fn launch_custom_command_for_instance(
        &self,
        instance_id: &str,
        clone_id: Option<&str>,
        spec: &LaunchCommandSpec,
        extra_secrets: Vec<String>,
        force_multi_launch: bool,
    ) -> DmcResult<LaunchHandle> {
        let p = self.persistent()?;
        validate_id(instance_id)?;
        self.require_no_install_in_progress(instance_id, clone_id)?;
        let guard = self
            .acquire_launch_lock(instance_id, clone_id, force_multi_launch, &p.db)
            .await?;

        // 正式实例若存在未清理的 `.dmc/pending_op.json`（上次改写中断），必须拒绝启动防脏读。
        let trusted_game_dir = resolve_trusted_target_async(p, instance_id, clone_id, true)
            .await?
            .game_dir;

        if clone_id.is_none() {
            recover_saves_before_launch(trusted_game_dir.clone(), &p.db, instance_id).await?;
        }
        let mut effective_spec = spec.clone();
        if !effective_spec.working_dir.as_os_str().is_empty()
            && effective_spec.working_dir != trusted_game_dir
        {
            return Err(DmcError::sandbox_violation(format!(
                "Untrusted working_dir '{}' rejected; launch must stay within '{}'",
                effective_spec.working_dir.display(),
                trusted_game_dir.display()
            )));
        }
        effective_spec.working_dir = trusted_game_dir;

        self.spawn_tracked_process_with_run_id(
            p,
            new_run_id(),
            instance_id,
            clone_id,
            effective_spec,
            extra_secrets,
            guard,
            CancellationToken::new(),
            false,
            None,
        )
        .await
    }

    /// 完整 Minecraft 启动流水线：
    /// 锁外完成耗时认证与 Java 探测，进入实例/副本锁后复核 `pending_op` 与配置 CAS 指纹，
    /// 确认一致后先持久化 `active_runs.state = 'STARTING'` 再拉起脱管 JVM。
    pub async fn launch_instance(
        &self,
        request: &LaunchRequest,
        version: &VersionJson,
        loader_patch: Option<&LoaderProfilePatch>,
        cancel: CancellationToken,
    ) -> DmcResult<LaunchHandle> {
        self.launch_instance_with_expected_fingerprint(request, version, loader_patch, None, cancel)
            .await
    }

    /// 带可选期望配置指纹（`expected_toml_sha256`）的启动流水线：
    /// 在单实例/副本锁内复核调用方审批时锁定的配置指纹，彻底取代跨实例全局互斥锁。
    pub async fn launch_instance_with_expected_fingerprint(
        &self,
        request: &LaunchRequest,
        version: &VersionJson,
        loader_patch: Option<&LoaderProfilePatch>,
        expected_toml_sha256: Option<&str>,
        cancel: CancellationToken,
    ) -> DmcResult<LaunchHandle> {
        self.launch_instance_with_preflight(request, version, expected_toml_sha256, cancel, async {
            Ok(loader_patch.map(Cow::Borrowed))
        })
        .await
    }

    /// 认证和匹配 Java 后补齐启动文件，随后在实例锁内复核配置并准备原生库。
    pub(crate) async fn launch_instance_with_preflight<'a>(
        &self,
        request: &LaunchRequest,
        version: &VersionJson,
        expected_toml_sha256: Option<&str>,
        cancel: CancellationToken,
        preflight: impl Future<Output = DmcResult<Option<Cow<'a, LoaderProfilePatch>>>>,
    ) -> DmcResult<LaunchHandle> {
        if cancel.is_cancelled() {
            return Err(DmcError::cancelled("Launch cancelled before preparation"));
        }

        let p = self.persistent()?;
        let clone_id = request.clone_id.as_deref();
        self.require_no_install_in_progress(&request.instance_id, clone_id)?;
        let target = resolve_trusted_target_async(p, &request.instance_id, clone_id, false).await?;
        target.verify_expected_fingerprint(expected_toml_sha256)?;

        let mut progress = clone_id.is_none().then(|| LaunchProgress {
            events: self.events().clone(),
            instance_id: request.instance_id.clone(),
            run_id: None,
            complete: false,
        });
        if clone_id.is_none() {
            self.events()
                .publish_launch_stage(&request.instance_id, None, LaunchStage::Auth);
        }
        let auth = self
            .prepare_launch_auth_for_instance(
                &target.config,
                request.account_id_override.as_deref(),
                cancel.child_token(),
            )
            .await?;
        if cancel.is_cancelled() {
            return Err(DmcError::cancelled("Launch cancelled after authentication"));
        }

        self.prepare_launch_javaagents(&auth.extra_jvm_args, &cancel)
            .await?;

        let host = HostPlatform::current();
        if clone_id.is_none() {
            self.events()
                .publish_launch_stage(&request.instance_id, None, LaunchStage::Java);
        }
        let java_path = self
            .resolve_launch_java(&target.config, version, host, &cancel)
            .await?;
        let loader_patch = preflight.await?;
        self.ensure_macos_jna_patch(version, &p.paths.data_root, host, cancel.child_token())
            .await?;

        let global_mem = self.config.read().await.default_memory_mb;

        let extra_secrets = if auth.access_token.is_empty() || auth.access_token == "0" {
            Vec::new()
        } else {
            vec![auth.access_token.clone()]
        };

        let guard = target.lock_for_spawn(self, p, request, &cancel).await?;

        // 必须在持有实例锁且运行状态、pending_op 与配置指纹全部核验通过后，才通过 BoundDir 解包原生库。
        let run_id = new_run_id();
        if let Some(progress) = &mut progress {
            progress.run_id = Some(run_id.clone());
        }
        let run_isolation_id =
            (clone_id.is_none() && request.force_multi_launch).then(|| run_id.clone());
        let pool = SharedPool::from_data_root(&p.paths.data_root);
        if clone_id.is_none() {
            self.events().publish_launch_stage(
                &request.instance_id,
                Some(&run_id),
                LaunchStage::Natives,
            );
        }
        let natives_dir = crate::mc::launcher::natives::prepare_guarded(
            version.clone(),
            pool.clone(),
            host,
            target.game_dir.clone(),
            run_isolation_id.clone(),
        )
        .await?;

        let mut spec = build_launch_command_with_natives_dir(
            &LaunchBuildInput {
                instance: &target.config,
                game_dir: &target.game_dir,
                is_clone: clone_id.is_some(),
                java_path,
                pool: &pool,
                version,
                loader_patch: loader_patch.as_deref(),
                auth: &auth,
                host,
                system_total_memory_mb: cached_total_memory_mb(),
                global_memory_mb: (global_mem >= 512).then_some(global_mem),
                quick_play_override: request.quick_play_server.as_deref(),
                quick_play_singleplayer: request.quick_play_singleplayer.as_deref(),
            },
            Some(&natives_dir.path),
        )?;
        natives_dir.transfer();
        spec.working_dir = target.game_dir;

        self.spawn_tracked_process_with_run_id(
            p,
            run_id,
            &request.instance_id,
            clone_id,
            spec,
            extra_secrets,
            guard,
            cancel,
            run_isolation_id.is_some(),
            progress,
        )
        .await
    }

    /// 在 macOS 上为受影响的 MC 1.17–1.20.4 版本自动补齐 JNA 5.14.0 兼容库；离线失败仅告警并降级。
    async fn ensure_macos_jna_patch(
        &self,
        version: &VersionJson,
        data_root: &std::path::Path,
        host: HostPlatform,
        cancel: CancellationToken,
    ) -> DmcResult<()> {
        if !matches!(host.os, crate::java::HostOs::MacOs) {
            return Ok(());
        }
        let version = version.clone();
        let pool = SharedPool::from_data_root(data_root);
        let missing = tokio::task::spawn_blocking(move || {
            crate::mc::macos_jna::collect_missing_macos_jna_items(&version, &pool, host)
        })
        .await
        .map_err(|err| DmcError::internal(format!("Check macOS JNA patch task failed: {err}")))??;
        if missing.is_empty() {
            return Ok(());
        }
        let task_id = format!("macos_jna_{}", ulid::Ulid::new());
        match self
            .downloader
            .download_batch(task_id, "补齐 macOS JNA 5.14.0 兼容库", missing, cancel)
            .await
        {
            Ok(_) => Ok(()),
            Err(err) if err.code == ErrorCode::Cancelled => Err(err),
            Err(err) => {
                tracing::warn!(
                    code = %err.code,
                    "macOS JNA 5.14.0 compatibility download failed, falling back to manifest JNA"
                );
                Ok(())
            }
        }
    }
}

/// A started launch attempt must close its UI stages even when its caller goes away.
pub(super) struct LaunchProgress {
    events: crate::EventBus,
    instance_id: String,
    run_id: Option<String>,
    complete: bool,
}

impl Drop for LaunchProgress {
    fn drop(&mut self) {
        if !self.complete {
            self.events.publish_launch_stage(
                &self.instance_id,
                self.run_id.as_deref(),
                LaunchStage::Failed,
            );
        }
    }
}
