//! Metadata-driven Java discovery/matching, instance-locked launching, and graceful process stop.
//! 启动与运行时编排：负责本地 Java 探测与元数据匹配、与写操作同锁的 `STARTING` 登记启动及优雅停机。

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use sysinfo::System;
use tokio_util::sync::CancellationToken;

use crate::error::{DmcError, DmcResult};
use crate::events::{McProcessStateEvent, TOPIC_MC_PROCESS_STATE};
use crate::java::{
    detect_rosetta_status, ensure_rosetta_ready, plan_java_runtime, scan_local_javas, HostPlatform,
    JavaMatchRequest,
};
use crate::mc::{
    build_launch_command, LaunchBuildInput, LaunchCommandSpec, LogRedactorFn, RunLifecycleHook,
    SharedPool, VersionJson,
};
use crate::security::RedactionExit;
use crate::types::{
    JavaInstallPlan, JavaMode, JavaRuntimeInfo, LaunchHandle, LaunchRequest, LoaderProfilePatch,
    RunState,
};

use super::AppCore;

const DEFAULT_STOP_GRACE_TIMEOUT: Duration = Duration::from_secs(2);

impl AppCore {
    // ── Java Discovery & Metadata-Driven Matching ────────────────────────────

    pub async fn probe_local_java(&self) -> DmcResult<Vec<JavaRuntimeInfo>> {
        let data_root = self
            .persistent
            .as_ref()
            .map(|p| p.paths.data_root.as_path());
        Ok(scan_local_javas(data_root).await)
    }

    pub async fn match_java_for_mc(
        &self,
        mc_version: &str,
        required_major: u32,
        component_name: Option<&str>,
    ) -> DmcResult<JavaInstallPlan> {
        let installed = self.probe_local_java().await?;
        self.match_java_with_installed(mc_version, required_major, component_name, &installed)
    }

    pub fn match_java_with_installed(
        &self,
        mc_version: &str,
        required_major: u32,
        component_name: Option<&str>,
        installed: &[JavaRuntimeInfo],
    ) -> DmcResult<JavaInstallPlan> {
        let host = HostPlatform::current();
        plan_java_runtime(
            &JavaMatchRequest {
                mc_version: mc_version.to_string(),
                required_java_major: required_major,
                mojang_component: component_name.map(str::to_string),
                host,
            },
            installed,
        )
    }

    // ── Process Launching & Lifecycle Control ────────────────────────────────

    fn log_redactor_fn(&self) -> LogRedactorFn {
        let redactor = Arc::clone(&self.redactor);
        Arc::new(move |line: &str| redactor.redact_for_exit(RedactionExit::GameLog, line))
    }

    /// Launches a custom command bound to an instance under the exact same `InstanceLockManager`
    /// mutex used by `save_instance`, registering `STARTING` -> `RUNNING` -> `EXITED` in `AppDb`
    /// and streaming real-time `Redactor`-scrubbed logs to `.dmc/game_logs/<run_id>.log`.
    pub async fn launch_custom_command_for_instance(
        &self,
        instance_id: &str,
        clone_id: Option<&str>,
        spec: &LaunchCommandSpec,
        extra_secrets: Vec<String>,
        force_multi_launch: bool,
    ) -> DmcResult<LaunchHandle> {
        let p = self.persistent()?;
        let _guard = if clone_id.is_none() && !force_multi_launch {
            self.instance_locks
                .acquire_for_write(instance_id, &p.db)
                .await?
        } else {
            self.instance_locks.acquire(instance_id).await?
        };

        let _instance = p.instance_store.load_instance(instance_id)?;
        let mut effective_spec = spec.clone();
        if effective_spec.working_dir.as_os_str().is_empty() {
            effective_spec.working_dir = match clone_id {
                Some(cid) => p.paths.data_root.join("clones").join(cid),
                None => p.paths.instances_dir().join(instance_id),
            };
        }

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
    /// resolves auth tokens and Java runtime, builds the sanitized JVM launch command, then
    /// acquires the instance lock to atomically register `STARTING` and spawn the detached process.
    pub async fn launch_instance(
        &self,
        request: &LaunchRequest,
        version: &VersionJson,
        loader_patch: Option<&LoaderProfilePatch>,
        cancel: CancellationToken,
    ) -> DmcResult<LaunchHandle> {
        let p = self.persistent()?;
        let instance = p.instance_store.load_instance(&request.instance_id)?;

        let auth = self
            .prepare_launch_auth(
                &request.instance_id,
                request.account_id_override.as_deref(),
                cancel,
            )
            .await?;

        let host = HostPlatform::current();
        let java_path = if instance.runtime.java_mode == JavaMode::Custom
            && !instance.runtime.java_path.trim().is_empty()
        {
            PathBuf::from(&instance.runtime.java_path)
        } else {
            let plan = self
                .match_java_for_mc(
                    &instance.game.mc_version,
                    version.required_java_major(),
                    version.java_component(),
                )
                .await?;
            if plan.requires_rosetta {
                let status = detect_rosetta_status(host);
                ensure_rosetta_ready(&plan, &status)?;
            }
            plan.existing_match.map(|j| j.path).ok_or_else(|| {
                DmcError::not_found(format!(
                    "No local Java {} ({:?}) runtime found for Minecraft {}",
                    plan.required_major, plan.target_arch, instance.game.mc_version
                ))
            })?
        };

        let is_clone = request.clone_id.is_some();
        let game_dir = match request.clone_id.as_deref() {
            Some(cid) => p.paths.data_root.join("clones").join(cid),
            None => p.paths.instances_dir().join(&instance.id),
        };
        let pool = SharedPool::from_data_root(&p.paths.data_root);

        let mut sys = System::new();
        sys.refresh_memory();
        let system_total_memory_mb = Some(sys.total_memory() / (1024 * 1024));

        let spec = build_launch_command(&LaunchBuildInput {
            instance: &instance,
            game_dir: &game_dir,
            is_clone,
            java_path,
            pool: &pool,
            version,
            loader_patch,
            auth: &auth,
            host,
            system_total_memory_mb,
            quick_play_override: request.quick_play_server.as_deref(),
        })?;

        let extra_secrets = if auth.access_token.is_empty() || auth.access_token == "0" {
            Vec::new()
        } else {
            vec![auth.access_token.clone()]
        };

        self.launch_custom_command_for_instance(
            &request.instance_id,
            request.clone_id.as_deref(),
            &spec,
            extra_secrets,
            request.force_multi_launch,
        )
        .await
    }

    /// Gracefully stops a running process and waits until logs are flushed and `active_runs`
    /// transitions to `EXITED`.
    pub async fn stop_run(&self, run_id: &str) -> DmcResult<()> {
        self.stop_run_with_timeout(run_id, DEFAULT_STOP_GRACE_TIMEOUT)
            .await
    }

    /// Gracefully stops a running process with a custom `grace_timeout` before force-killing.
    pub async fn stop_run_with_timeout(
        &self,
        run_id: &str,
        grace_timeout: Duration,
    ) -> DmcResult<()> {
        let mut rx = self.events.subscribe();
        self.process_manager.stop_run(run_id, grace_timeout).await?;

        let deadline = tokio::time::Instant::now() + grace_timeout + Duration::from_secs(3);
        while tokio::time::Instant::now() < deadline {
            if !self
                .process_manager
                .active_run_ids()
                .await
                .iter()
                .any(|id| id == run_id)
            {
                let still_in_db = self
                    .persistent
                    .as_ref()
                    .and_then(|p| p.db.list_non_exited_runs().ok())
                    .is_some_and(|runs| runs.iter().any(|r| r.run_id == run_id));
                if !still_in_db {
                    return Ok(());
                }
            }

            if let Ok(Ok(env)) = tokio::time::timeout(Duration::from_millis(50), rx.recv()).await {
                if env.topic == TOPIC_MC_PROCESS_STATE {
                    if let Ok(state_ev) = serde_json::from_value::<McProcessStateEvent>(env.payload)
                    {
                        if state_ev.run_id == run_id && state_ev.state == RunState::Exited {
                            return Ok(());
                        }
                    }
                }
            }
        }
        Ok(())
    }
}
