//! Trusted instance/clone launch orchestration, in-lock baseline verification, and verified stop.
//! 启动与运行时编排：受信实例/副本目录解析、`pending_op` 与快照指纹复核、全链路取消保护及精确停机终态核验。

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use sysinfo::System;
use tokio_util::sync::CancellationToken;

use crate::error::{DmcError, DmcResult, ErrorCode};
use crate::events::TOPIC_MC_PROCESS_STATE;
use crate::java::{detect_rosetta_status, ensure_rosetta_ready, HostPlatform};
use crate::mc::{
    build_launch_command, LaunchBuildInput, LaunchCommandSpec, LogRedactorFn, RunLifecycleHook,
    SharedPool, VersionJson,
};
use crate::security::RedactionExit;
use crate::storage::validate_id;
use crate::types::{
    InstanceConfig, JavaMode, LaunchHandle, LaunchRequest, LoaderProfilePatch, RunState,
};

use super::java_tools::verify_javaagent_jar_present;
use super::{AppCore, PersistentState};

const DEFAULT_STOP_GRACE_TIMEOUT: Duration = Duration::from_secs(2);

/// Resolves `(config_snapshot, raw_toml_sha256, trusted_game_dir)` from either `<DataRoot>/instances/<id>`
/// or an existing verified clone `<DataRoot>/clones/<clone_id>` belonging to `instance_id` (A1, A6).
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

    /// Launches a custom command bound to a validated instance or registered clone under
    /// `InstanceLockManager`, enforcing `require_no_pending_op` (A2) and confining `working_dir`
    /// strictly to the trusted resolved target directory (A1).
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
        if let Some(cid) = clone_id {
            validate_id(cid)?;
        }

        let _guard = if clone_id.is_none() && !force_multi_launch {
            self.instance_locks
                .acquire_for_write(instance_id, &p.db)
                .await?
        } else {
            self.instance_locks.acquire(instance_id).await?
        };

        if clone_id.is_none() {
            // A2: Block launching any formal instance (even force_multi_launch) that holds a residual pending_op.json!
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

        let hook: Arc<dyn RunLifecycleHook> = Arc::clone(&p.run_hook) as Arc<dyn RunLifecycleHook>;
        self.process_manager
            .spawn_process(
                instance_id,
                clone_id,
                &effective_spec,
                extra_secrets,
                self.log_redactor_fn(),
                hook,
            )
            .await
    }

    /// Full Minecraft launch pipeline:
    /// 1. Reads a single consistent `(InstanceConfig, toml_sha256, game_dir)` snapshot from the target (A1, A6);
    /// 2. Prepares auth tokens (verifying `authlib-injector.jar` for Yggdrasil, A19) and matches Java with full `CancellationToken` checks (A7);
    /// 3. Acquires the instance lock cancellably, verifies `require_no_pending_op` (A2) and unchanged `(mutation_rev, toml_sha256)` (A6), and spawns!
    pub async fn launch_instance(
        &self,
        request: &LaunchRequest,
        version: &VersionJson,
        loader_patch: Option<&LoaderProfilePatch>,
        cancel: CancellationToken,
    ) -> DmcResult<LaunchHandle> {
        if cancel.is_cancelled() {
            return Err(DmcError::cancelled("Launch cancelled before preparation"));
        }

        let p = self.persistent()?;
        let clone_id = request.clone_id.as_deref();
        let (target_instance, baseline_fp, trusted_game_dir) =
            resolve_trusted_target(p, &request.instance_id, clone_id)?;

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
            if clone_id.is_none() && !request.force_multi_launch {
                self.instance_locks
                    .acquire_for_write(&request.instance_id, &p.db)
                    .await
            } else {
                self.instance_locks.acquire(&request.instance_id).await
            }
        };
        let _guard = tokio::select! {
            biased;
            () = cancel.cancelled() => {
                return Err(DmcError::cancelled("Launch cancelled while waiting for instance lock"));
            }
            res = lock_fut => res?,
        };

        // Final cancellation check before STARTING registration (A7).
        if cancel.is_cancelled() {
            return Err(DmcError::cancelled("Launch cancelled before process spawn"));
        }

        if clone_id.is_none() {
            p.instance_store
                .require_no_pending_op(&request.instance_id)?;
        }

        // Re-verify baseline `(mutation_rev, toml_sha256)` under the instance lock (A6).
        let (latest_cfg, latest_fp, _) = resolve_trusted_target(p, &request.instance_id, clone_id)?;
        if latest_cfg.mutation_rev != target_instance.mutation_rev || latest_fp != baseline_fp {
            return Err(DmcError::new(
                ErrorCode::CloneBaseConflict,
                "Instance configuration changed during launch preparation; please retry launch",
            ));
        }

        let hook: Arc<dyn RunLifecycleHook> = Arc::clone(&p.run_hook) as Arc<dyn RunLifecycleHook>;
        self.process_manager
            .spawn_process(
                &request.instance_id,
                clone_id,
                &spec,
                extra_secrets,
                self.log_redactor_fn(),
                hook,
            )
            .await
    }

    /// Gracefully stops a running process and waits until logs are flushed and `active_runs`
    /// transitions to `EXITED`.
    pub async fn stop_run(&self, run_id: &str) -> DmcResult<()> {
        self.stop_run_with_timeout(run_id, DEFAULT_STOP_GRACE_TIMEOUT)
            .await
    }

    /// Gracefully stops a running process, using event broadcasts strictly as wakeups while
    /// propagating DB errors and verifying terminal `EXITED` persistence before returning (A8).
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
            let record = tokio::task::spawn_blocking(move || db.get_run(&rid))
                .await
                .map_err(|err| DmcError::internal(format!("DB get_run task failed: {err}")))??;
            if record.is_some_and(|r| r.state != RunState::Exited) {
                return Ok(false);
            }
        }

        Ok(true)
    }
}
