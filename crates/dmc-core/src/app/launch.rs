//! 受信实例/副本启动编排、分域锁隔离与带重对账的停机等待。
//!
//! 守住核心安全边界：正式实例与隔离副本分锁互不干扰，正式实例启动与改写共用同一把单实例锁，
//! 锁内拦截未完成的 `.dmc/pending_op.json`、校验配置乐观锁指纹，并先落盘 `STARTING` 再拉起进程。

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use sysinfo::System;
use tokio_util::sync::CancellationToken;

use crate::error::{DmcError, DmcResult, ErrorCode};
use crate::events::TOPIC_MC_PROCESS_STATE;
use crate::java::{detect_rosetta_status, ensure_rosetta_ready, HostPlatform};
use crate::mc::{
    build_launch_command, clones, LaunchBuildInput, LaunchCommandSpec, LogRedactorFn,
    RunLifecycleHook, SharedPool, VersionJson,
};
use crate::security::RedactionExit;
use crate::storage::validate_id;
use crate::types::{
    InstanceConfig, JavaMode, LaunchHandle, LaunchRequest, LoaderProfilePatch, RunState,
};

use super::adapters::DbRunLifecycleHook;
use super::java_tools::verify_javaagent_jar_present;
use super::{AppCore, PersistentState};

const DEFAULT_STOP_GRACE_TIMEOUT: Duration = Duration::from_secs(2);

/// 从受信任根目录解析目标配置、原始 TOML SHA-256 指纹与受限游戏目录；
/// 副本启动时会校验 `clone_cfg.id == instance_id`，防止跨实例越权借用副本。
fn resolve_trusted_target(
    p: &PersistentState,
    instance_id: &str,
    clone_id: Option<&str>,
) -> DmcResult<(InstanceConfig, String, PathBuf)> {
    validate_id(instance_id)?;
    match clone_id {
        None => {
            let (cfg, fp) = p
                .instance_store
                .load_instance_with_fingerprint(instance_id)?;
            let dir = p.paths.instances_dir().join(&cfg.id);
            Ok((cfg, fp, dir))
        }
        Some(cid) => {
            let (clone_cfg, fp) = p.instance_store.load_clone_with_fingerprint(cid)?;
            if clone_cfg.id != instance_id {
                return Err(DmcError::invalid_params(format!(
                    "Clone '{cid}' belongs to instance '{}', not '{instance_id}'",
                    clone_cfg.id
                )));
            }
            let dir = p.paths.data_root.join("clones").join(cid);
            Ok((clone_cfg, fp, dir))
        }
    }
}

impl AppCore {
    fn log_redactor_fn(&self) -> LogRedactorFn {
        let redactor = Arc::clone(&self.redactor);
        Arc::new(move |line: &str| redactor.redact_for_exit(RedactionExit::GameLog, line))
    }

    /// 在已持锁状态下孵化受控进程：若为托管 M3 隔离副本，则锁内预采启动时刻指纹、挂载带自动验真的钩子，
    /// 并在释放副本锁前登记 `pending_trial_run_id`，杜绝试跑退出后事后改包绕过验证。
    async fn spawn_tracked_process(
        &self,
        p: &PersistentState,
        instance_id: &str,
        clone_id: Option<&str>,
        spec: &LaunchCommandSpec,
        extra_secrets: Vec<String>,
    ) -> DmcResult<LaunchHandle> {
        let launch_fps = if let Some(cid) = clone_id {
            let (data_root, cid_owned) = (p.paths.data_root.clone(), cid.to_owned());
            tokio::task::spawn_blocking(move || {
                clones::snapshot_clone_fingerprints(&data_root, &cid_owned)
            })
            .await
            .map_err(|err| DmcError::internal(format!("Clone fingerprint task failed: {err}")))??
        } else {
            None
        };
        let hook: Arc<dyn RunLifecycleHook> = if clone_id.is_some() {
            Arc::new(DbRunLifecycleHook::with_data_root(
                Arc::clone(&p.db),
                p.paths.data_root.clone(),
            ))
        } else {
            Arc::clone(&p.run_hook) as Arc<dyn RunLifecycleHook>
        };
        let handle = self
            .process_manager
            .spawn_process(
                instance_id,
                clone_id,
                spec,
                extra_secrets,
                self.log_redactor_fn(),
                hook,
            )
            .await?;
        if let (Some(cid), Some(fps)) = (clone_id, launch_fps) {
            let (data_root, cid_owned, run_id) = (
                p.paths.data_root.clone(),
                cid.to_owned(),
                handle.run_id.clone(),
            );
            tokio::task::spawn_blocking(move || {
                clones::record_pending_trial(&data_root, &cid_owned, &run_id, fps)
            })
            .await
            .map_err(|err| DmcError::internal(format!("Record pending trial failed: {err}")))??;
        }
        Ok(handle)
    }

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
        // 副本走独立锁以免阻塞玩家玩正式实例；正式实例默认走 `acquire_for_write` 与改写共用同把锁。
        let _guard = match clone_id {
            Some(cid) => self.instance_locks.acquire_for_clone(cid, &p.db).await?,
            None if !force_multi_launch => {
                self.instance_locks
                    .acquire_for_write(instance_id, &p.db)
                    .await?
            }
            None => self.instance_locks.acquire(instance_id).await?,
        };

        // 正式实例若存在未清理的 `.dmc/pending_op.json`（上次改写中断），必须拒绝启动防脏读。
        if clone_id.is_none() {
            p.instance_store.require_no_pending_op(instance_id)?;
        }

        let (_target_cfg, _fp, trusted_game_dir) =
            resolve_trusted_target(p, instance_id, clone_id)?;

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

        self.spawn_tracked_process(p, instance_id, clone_id, &effective_spec, extra_secrets)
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
        if cancel.is_cancelled() {
            return Err(DmcError::cancelled("Launch cancelled before preparation"));
        }

        let p = self.persistent()?;
        let clone_id = request.clone_id.as_deref();
        let (target_instance, baseline_fp, trusted_game_dir) =
            resolve_trusted_target(p, &request.instance_id, clone_id)?;
        if expected_toml_sha256.is_some_and(|exp| exp != baseline_fp) {
            return Err(DmcError::new(
                ErrorCode::CloneBaseConflict,
                "Instance configuration changed during launch preparation; please retry launch",
            ));
        }

        let auth = self
            .prepare_launch_auth_for_instance(
                &target_instance,
                request.account_id_override.as_deref(),
                cancel.child_token(),
            )
            .await?;
        if cancel.is_cancelled() {
            return Err(DmcError::cancelled("Launch cancelled after authentication"));
        }

        verify_javaagent_jar_present(&auth.extra_jvm_args)?;

        let host = HostPlatform::current();
        let java_path = if target_instance.runtime.java_mode == JavaMode::Custom
            && !target_instance.runtime.java_path.trim().is_empty()
        {
            PathBuf::from(&target_instance.runtime.java_path)
        } else {
            let installed = tokio::select! {
                biased;
                () = cancel.cancelled() => {
                    return Err(DmcError::cancelled("Launch cancelled during Java runtime scan"));
                }
                res = self.probe_local_java() => res?,
            };
            let plan = self.match_java_with_installed(
                &target_instance.game.mc_version,
                version.required_java_major(),
                version.java_component(),
                &installed,
            )?;
            if plan.requires_rosetta {
                let status = detect_rosetta_status(host);
                ensure_rosetta_ready(&plan, &status)?;
            }
            plan.existing_match.map(|j| j.path).ok_or_else(|| {
                DmcError::not_found(format!(
                    "No local Java {} ({:?}) runtime found for Minecraft {}",
                    plan.required_major, plan.target_arch, target_instance.game.mc_version
                ))
            })?
        };

        let pool = SharedPool::from_data_root(&p.paths.data_root);
        let mut sys = System::new();
        sys.refresh_memory();
        let system_total_memory_mb = Some(sys.total_memory() / (1024 * 1024));

        let mut spec = build_launch_command(&LaunchBuildInput {
            instance: &target_instance,
            game_dir: &trusted_game_dir,
            is_clone: clone_id.is_some(),
            java_path,
            pool: &pool,
            version,
            loader_patch,
            auth: &auth,
            host,
            system_total_memory_mb,
            quick_play_override: request.quick_play_server.as_deref(),
        })?;
        spec.working_dir = trusted_game_dir.clone();

        let extra_secrets = if auth.access_token.is_empty() || auth.access_token == "0" {
            Vec::new()
        } else {
            vec![auth.access_token.clone()]
        };

        let lock_fut = async {
            match clone_id {
                Some(cid) => self.instance_locks.acquire_for_clone(cid, &p.db).await,
                None if !request.force_multi_launch => {
                    self.instance_locks
                        .acquire_for_write(&request.instance_id, &p.db)
                        .await
                }
                None => self.instance_locks.acquire(&request.instance_id).await,
            }
        };
        let _guard = tokio::select! {
            biased;
            () = cancel.cancelled() => {
                return Err(DmcError::cancelled("Launch cancelled while waiting for instance lock"));
            }
            res = lock_fut => res?,
        };

        if cancel.is_cancelled() {
            return Err(DmcError::cancelled("Launch cancelled before process spawn"));
        }

        // 锁内拦截半残标记，并对 `mutation_rev` 与原始 TOML SHA-256 做乐观锁复核，防止准备期间配置已被改写。
        if clone_id.is_none() {
            p.instance_store
                .require_no_pending_op(&request.instance_id)?;
        }

        let (latest_cfg, latest_fp, _) = resolve_trusted_target(p, &request.instance_id, clone_id)?;
        if latest_cfg.mutation_rev != target_instance.mutation_rev || latest_fp != baseline_fp {
            return Err(DmcError::new(
                ErrorCode::CloneBaseConflict,
                "Instance configuration changed during launch preparation; please retry launch",
            ));
        }

        self.spawn_tracked_process(p, &request.instance_id, clone_id, &spec, extra_secrets)
            .await
    }

    /// 使用默认宽限期（2 秒）优雅停止运行中的游戏进程，并等待退出状态落库。
    pub async fn stop_run(&self, run_id: &str) -> DmcResult<()> {
        self.stop_run_with_timeout(run_id, DEFAULT_STOP_GRACE_TIMEOUT)
            .await
    }

    /// 在指定宽限期内停止进程并确认 SQLite `active_runs` 已持久化为 `EXITED`：
    /// 仅把事件总线作为即时唤醒信号，数据库报错如实向上透传，必要时触发 OS 进程重对账。
    pub async fn stop_run_with_timeout(
        &self,
        run_id: &str,
        grace_timeout: Duration,
    ) -> DmcResult<()> {
        let mut rx = self.events.subscribe();
        self.process_manager.stop_run(run_id, grace_timeout).await?;

        let deadline = tokio::time::Instant::now() + grace_timeout + Duration::from_secs(3);
        loop {
            if self.is_run_fully_exited(run_id).await? {
                return Ok(());
            }

            let now = tokio::time::Instant::now();
            if now >= deadline {
                return Err(DmcError::internal(format!(
                    "Timed out waiting for run '{run_id}' to exit and persist EXITED state"
                )));
            }

            let wait_slice = (deadline - now).min(Duration::from_millis(50));
            if let Ok(Ok(env)) = tokio::time::timeout(wait_slice, rx.recv()).await {
                if env.topic == TOPIC_MC_PROCESS_STATE {
                    continue;
                }
            }
        }
    }

    async fn is_run_fully_exited(&self, run_id: &str) -> DmcResult<bool> {
        if self
            .process_manager
            .active_run_ids()
            .await
            .iter()
            .any(|id| id == run_id)
        {
            return Ok(false);
        }

        if let Some(p) = &self.persistent {
            let db = Arc::clone(&p.db);
            let rid = run_id.to_owned();
            let exited = tokio::task::spawn_blocking(move || -> DmcResult<bool> {
                let mut record = db.get_run(&rid)?;
                if record.as_ref().is_some_and(|r| r.state != RunState::Exited) {
                    db.reconcile_active_runs()?;
                    record = db.get_run(&rid)?;
                }
                Ok(!record.is_some_and(|r| r.state != RunState::Exited))
            })
            .await
            .map_err(|err| DmcError::internal(format!("DB get_run task failed: {err}")))??;
            if !exited {
                return Ok(false);
            }
        }

        Ok(true)
    }
}
