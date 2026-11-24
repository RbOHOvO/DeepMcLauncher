use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use sysinfo::{Pid, ProcessesToUpdate, Signal, System};
use tokio::fs::OpenOptions;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::{mpsc, Mutex};

use crate::error::{DmcError, DmcResult};
use crate::events::{
    EventBus, McLogBatch, McProcessStateEvent, TOPIC_MC_LOG_BATCH, TOPIC_MC_PROCESS_STATE,
};
use crate::java::matcher::parse_mc_version_tuple;
use crate::java::probe::{HostOs, HostPlatform};
use crate::mc::manifest::{maven_coord_to_rel_path, RuleContext, VersionJson};
use crate::mc::pool::SharedPool;
use crate::types::{
    ActiveRunRecord, InstanceConfig, LaunchAuthTokens, LaunchHandle, LoaderProfilePatch,
    MemoryMode, RunState,
};

const LOG_BATCH_INTERVAL: Duration = Duration::from_millis(50);
const LOG_BATCH_MAX_LINES: usize = 200;

/// Redaction hook applied to every stdout/stderr line before writing to disk or EventBus (INV-04).
pub type LogRedactorFn = Arc<dyn Fn(&str) -> String + Send + Sync>;

/// Lifecycle callback trait ensuring `active_runs` persists `STARTING` *before* spawning the JVM.
#[async_trait]
pub trait RunLifecycleHook: Send + Sync {
    async fn on_starting(&self, record: &ActiveRunRecord) -> DmcResult<()>;
    async fn on_running(
        &self,
        run_id: &str,
        pid: u32,
        proc_start_time_ns: Option<i64>,
    ) -> DmcResult<()>;
    async fn on_exited(&self, run_id: &str, exit_code: Option<i32>) -> DmcResult<()>;
}

/// Default no-op lifecycle hook for standalone tests or callers without a database attached.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopRunLifecycleHook;

#[async_trait]
impl RunLifecycleHook for NoopRunLifecycleHook {
    async fn on_starting(&self, _record: &ActiveRunRecord) -> DmcResult<()> {
        Ok(())
    }

    async fn on_running(
        &self,
        _run_id: &str,
        _pid: u32,
        _proc_start_time_ns: Option<i64>,
    ) -> DmcResult<()> {
        Ok(())
    }

    async fn on_exited(&self, _run_id: &str, _exit_code: Option<i32>) -> DmcResult<()> {
        Ok(())
    }
}

/// Complete launch command specification. Custom `Debug` scrubs `--accessToken` values.
#[derive(Clone, PartialEq, Eq)]
pub struct LaunchCommandSpec {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub working_dir: PathBuf,
    pub env: BTreeMap<String, String>,
}

impl fmt::Debug for LaunchCommandSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut redacted_args = Vec::with_capacity(self.args.len());
        let mut redact_next = false;
        for arg in &self.args {
            if redact_next {
                redacted_args.push("<REDACTED:mc_token>".to_string());
                redact_next = false;
            } else if arg == "--accessToken" {
                redacted_args.push(arg.clone());
                redact_next = true;
            } else if arg.starts_with("--accessToken=") {
                redacted_args.push("--accessToken=<REDACTED:mc_token>".to_string());
            } else {
                redacted_args.push(arg.clone());
            }
        }

        f.debug_struct("LaunchCommandSpec")
            .field("program", &self.program)
            .field("args", &redacted_args)
            .field("working_dir", &self.working_dir)
            .field("env_keys", &self.env.keys().collect::<Vec<_>>())
            .finish()
    }
}

/// Input parameters for assembling a complete Minecraft JVM command line.
pub struct LaunchBuildInput<'a> {
    pub instance: &'a InstanceConfig,
    pub game_dir: &'a Path,
    pub is_clone: bool,
    pub java_path: PathBuf,
    pub pool: &'a SharedPool,
    pub version: &'a VersionJson,
    pub loader_patch: Option<&'a LoaderProfilePatch>,
    pub auth: &'a LaunchAuthTokens,
    pub host: HostPlatform,
    pub system_total_memory_mb: Option<u64>,
    pub quick_play_override: Option<&'a str>,
}

/// Computes a safe automatic JVM heap limit in MiB based on total host RAM.
pub fn compute_auto_memory_mb(total_system_mb: u64) -> u32 {
    let target = if total_system_mb <= 4096 {
        1536
    } else if total_system_mb <= 8192 {
        3072
    } else if total_system_mb <= 16_384 {
        4096
    } else {
        6144
    };
    target.clamp(1024, 8192)
}

/// Returns `true` if the Minecraft version supports modern 1.20+ `--quickPlayMultiplayer`.
pub fn supports_modern_quick_play(mc_version: &str) -> bool {
    match parse_mc_version_tuple(mc_version) {
        Some((major, minor, _)) => major >= 2 || (major == 1 && minor >= 20),
        None => true,
    }
}

/// Assembles the full cross-platform Minecraft JVM command line.
///
/// Guarantees:
/// - macOS automatically adds `-XstartOnFirstThread` without duplicates;
/// - Windows automatically adds `-Dfile.encoding=UTF-8` without duplicates;
/// - Quick-play switches cleanly between `--quickPlayMultiplayer` (1.20+/26.1) and `--server`/`--port` (<1.20);
/// - Authlib-injector `auth.extra_jvm_args` and user JVM args are preserved;
/// - Clones (`is_clone == true`) never invoke `[hooks]`.
pub fn build_launch_command(input: &LaunchBuildInput<'_>) -> DmcResult<LaunchCommandSpec> {
    let has_custom_res =
        input.instance.runtime.window_width > 0 && input.instance.runtime.window_height > 0;
    let mut rule_ctx = RuleContext::for_platform(input.host)
        .with_feature("has_custom_resolution", has_custom_res)
        .with_feature("is_demo_user", false);

    let quick_play_target = input
        .quick_play_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let configured = input.instance.runtime.quick_play_server.trim();
            if configured.is_empty() {
                None
            } else {
                Some(configured)
            }
        });
    if quick_play_target.is_some() && supports_modern_quick_play(&input.instance.game.mc_version) {
        rule_ctx = rule_ctx.with_feature("is_quick_play_multiplayer", true);
    }

    // 1. Assemble deduplicated classpath.
    let cp_sep = match input.host.os {
        HostOs::Windows => ";",
        HostOs::MacOs | HostOs::Linux => ":",
    };
    let mut cp_entries: Vec<String> = Vec::new();
    let mut seen_cp: BTreeSet<String> = BTreeSet::new();
    let mut push_cp = |path: PathBuf| {
        let s = path.to_string_lossy().into_owned();
        if seen_cp.insert(s.clone()) {
            cp_entries.push(s);
        }
    };

    if let Some(patch) = input.loader_patch {
        for lib in &patch.libraries {
            let resolved = if lib.path.is_absolute() {
                lib.path.clone()
            } else {
                input.pool.libraries_dir().join(&lib.path)
            };
            push_cp(resolved);
        }
    }
    for lib in input.version.active_libraries(&rule_ctx) {
        let rel = lib
            .downloads
            .as_ref()
            .and_then(|d| d.artifact.as_ref())
            .and_then(|a| a.path.clone())
            .filter(|p| !p.is_empty())
            .map(Ok)
            .unwrap_or_else(|| maven_coord_to_rel_path(&lib.name))?;
        push_cp(input.pool.library_path(&rel));
    }
    push_cp(input.pool.client_jar_path(&input.version.id));
    let classpath = cp_entries.join(cp_sep);

    // 2. Placeholder substitution map.
    let natives_dir = input.game_dir.join(".dmc").join("natives");
    let asset_index_id = input
        .version
        .asset_index
        .as_ref()
        .map(|a| a.id.as_str())
        .or(input.version.assets.as_deref())
        .unwrap_or("legacy");
    let version_type = input.version.version_type.as_deref().unwrap_or("release");

    let mut vars: BTreeMap<&str, String> = BTreeMap::new();
    vars.insert(
        "${natives_directory}",
        natives_dir.to_string_lossy().into_owned(),
    );
    vars.insert("${launcher_name}", "DeepMinecraft".to_string());
    vars.insert("${launcher_version}", env!("CARGO_PKG_VERSION").to_string());
    vars.insert("${classpath}", classpath.clone());
    vars.insert(
        "${library_directory}",
        input.pool.libraries_dir().to_string_lossy().into_owned(),
    );
    vars.insert("${classpath_separator}", cp_sep.to_string());
    vars.insert("${auth_player_name}", input.auth.username.clone());
    vars.insert("${version_name}", input.version.id.clone());
    vars.insert(
        "${game_directory}",
        input.game_dir.to_string_lossy().into_owned(),
    );
    vars.insert(
        "${assets_root}",
        input.pool.assets_dir().to_string_lossy().into_owned(),
    );
    vars.insert("${assets_index_name}", asset_index_id.to_string());
    vars.insert("${auth_uuid}", input.auth.uuid.clone());
    vars.insert("${auth_access_token}", input.auth.access_token.clone());
    vars.insert("${user_type}", input.auth.user_type.clone());
    vars.insert("${version_type}", version_type.to_string());
    vars.insert("${clientid}", "0".to_string());
    vars.insert("${auth_xuid}", "0".to_string());
    vars.insert(
        "${resolution_width}",
        input.instance.runtime.window_width.to_string(),
    );
    vars.insert(
        "${resolution_height}",
        input.instance.runtime.window_height.to_string(),
    );
    if let Some(server) = quick_play_target {
        vars.insert("${quickPlayMultiplayer}", server.to_string());
    }

    // 3. Build JVM arguments.
    let memory_mb = match input.instance.runtime.memory_mode {
        MemoryMode::Fixed if input.instance.runtime.max_memory_mb >= 512 => {
            input.instance.runtime.max_memory_mb
        }
        _ => {
            let sys_mb = input.system_total_memory_mb.unwrap_or_else(|| {
                let mut sys = System::new();
                sys.refresh_memory();
                sys.total_memory() / (1024 * 1024)
            });
            compute_auto_memory_mb(sys_mb)
        }
    };

    let mut jvm_args: Vec<String> = vec![format!("-Xmx{memory_mb}M"), "-Xms512M".to_string()];

    // Collect manifest, loader, auth, and user JVM args.
    let manifest_jvm = input.version.resolved_jvm_args(&rule_ctx);
    let mut has_cp_flag = false;
    for raw in manifest_jvm {
        let substituted = substitute_vars(&raw, &vars);
        if substituted == "-cp" || substituted == "-classpath" {
            has_cp_flag = true;
        }
        jvm_args.push(substituted);
    }

    if let Some(patch) = input.loader_patch {
        for raw in &patch.extra_jvm_args {
            jvm_args.push(substitute_vars(raw, &vars));
        }
    }

    for raw in &input.auth.extra_jvm_args {
        jvm_args.push(substitute_vars(raw, &vars));
    }

    for raw in &input.instance.runtime.extra_jvm_args {
        jvm_args.push(substitute_vars(raw, &vars));
    }

    if !input.instance.runtime.window_title.trim().is_empty() {
        jvm_args.push(format!(
            "-Dminecraft.windowTitle={}",
            input.instance.runtime.window_title.trim()
        ));
    }

    // Platform mandatory flags (strictly deduplicated).
    if matches!(input.host.os, HostOs::MacOs)
        && !jvm_args.iter().any(|a| a == "-XstartOnFirstThread")
    {
        jvm_args.insert(0, "-XstartOnFirstThread".to_string());
    }
    if matches!(input.host.os, HostOs::Windows)
        && !jvm_args
            .iter()
            .any(|a| a.eq_ignore_ascii_case("-Dfile.encoding=UTF-8"))
    {
        jvm_args.insert(0, "-Dfile.encoding=UTF-8".to_string());
    }

    if !has_cp_flag {
        jvm_args.push("-cp".to_string());
        jvm_args.push(classpath);
    }

    // 4. Main class + game arguments.
    let main_class = input
        .loader_patch
        .map(|p| p.main_class.clone())
        .unwrap_or_else(|| input.version.main_class.clone());

    let mut game_args: Vec<String> = input
        .version
        .resolved_game_args(&rule_ctx)
        .into_iter()
        .map(|raw| substitute_vars(&raw, &vars))
        .collect();

    if let Some(patch) = input.loader_patch {
        for raw in &patch.extra_game_args {
            game_args.push(substitute_vars(raw, &vars));
        }
    }

    if input.instance.runtime.fullscreen && !game_args.iter().any(|a| a == "--fullscreen") {
        game_args.push("--fullscreen".to_string());
    }

    if let Some(server) = quick_play_target {
        if supports_modern_quick_play(&input.instance.game.mc_version) {
            if !game_args.iter().any(|a| a == "--quickPlayMultiplayer") {
                game_args.push("--quickPlayMultiplayer".to_string());
                game_args.push(server.to_string());
            }
        } else if !game_args.iter().any(|a| a == "--server") {
            let (host, port) = split_host_port(server);
            game_args.push("--server".to_string());
            game_args.push(host.to_string());
            game_args.push("--port".to_string());
            game_args.push(port.to_string());
        }
    }

    let mut args = jvm_args;
    args.push(main_class);
    args.extend(game_args);

    Ok(LaunchCommandSpec {
        program: input.java_path.clone(),
        args,
        working_dir: input.game_dir.to_path_buf(),
        env: BTreeMap::new(),
    })
}

fn substitute_vars(template: &str, vars: &BTreeMap<&str, String>) -> String {
    let mut out = template.to_string();
    for (key, value) in vars {
        if out.contains(key) {
            out = out.replace(key, value);
        }
    }
    out
}

fn split_host_port(server: &str) -> (&str, u16) {
    if let Some((host, port_str)) = server.rsplit_once(':') {
        if let Ok(port) = port_str.parse::<u16>() {
            return (host, port);
        }
    }
    (server, 25565)
}

#[derive(Debug)]
struct ManagedProcessEntry {
    pid: u32,
    kill_tx: Option<tokio::sync::oneshot::Sender<Duration>>,
}

/// Manages detached Minecraft subprocesses, `STARTING` persistence ordering,
/// 50ms redacted log batching, and graceful `stop_run`.
#[derive(Clone)]
pub struct ProcessLauncher {
    events: EventBus,
    active: Arc<Mutex<BTreeMap<String, ManagedProcessEntry>>>,
}

impl ProcessLauncher {
    pub fn new(events: EventBus) -> Self {
        Self {
            events,
            active: Arc::new(Mutex::new(BTreeMap::new())),
        }
    }

    /// Spawns a detached game process with guaranteed ordering:
    /// 1. Persists `STARTING` via `hook.on_starting` *before* spawning;
    /// 2. Spawns process in an isolated process group (`process_group(0)` / `CREATE_NEW_PROCESS_GROUP`);
    /// 3. Records `(pid, proc_start_time_ns)` via `hook.on_running`;
    /// 4. Streams redacted stdout/stderr lines to `.dmc/game_logs/<run_id>.log` and 50ms `McLogBatch` events;
    /// 5. Reports `EXITED` via `hook.on_exited` and `TOPIC_MC_PROCESS_STATE`.
    #[allow(clippy::too_many_arguments)]
    pub async fn spawn_process(
        &self,
        instance_id: &str,
        clone_id: Option<&str>,
        spec: &LaunchCommandSpec,
        secrets_to_scrub: Vec<String>,
        redactor: LogRedactorFn,
        hook: Arc<dyn RunLifecycleHook>,
    ) -> DmcResult<LaunchHandle> {
        let run_id = format!("run_{}", ulid::Ulid::new());
        let started_at = Utc::now().timestamp();

        let logs_dir = spec.working_dir.join(".dmc").join("game_logs");
        tokio::fs::create_dir_all(&logs_dir).await?;
        let log_file = logs_dir.join(format!("{run_id}.log"));

        // Step 1: Persist STARTING *before* OS process exists (INV-06 / M1 mandatory guarantee).
        let starting_record = ActiveRunRecord {
            run_id: run_id.clone(),
            instance_id: instance_id.to_string(),
            is_clone: clone_id.is_some(),
            clone_id: clone_id.map(str::to_string),
            state: RunState::Starting,
            pid: None,
            proc_start_time_ns: None,
            started_at,
            updated_at: started_at,
        };
        hook.on_starting(&starting_record).await?;
        self.events.publish_typed(
            TOPIC_MC_PROCESS_STATE,
            &McProcessStateEvent {
                run_id: run_id.clone(),
                instance_id: instance_id.to_string(),
                state: RunState::Starting,
                exit_code: None,
                message: None,
            },
        );

        // Step 2: Spawn detached child process.
        let mut cmd = Command::new(&spec.program);
        cmd.args(&spec.args)
            .current_dir(&spec.working_dir)
            .envs(&spec.env)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        #[cfg(unix)]
        {
            cmd.process_group(0);
        }
        #[cfg(windows)]
        {
            const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
            cmd.creation_flags(CREATE_NEW_PROCESS_GROUP);
        }

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(err) => {
                let _ = hook.on_exited(&run_id, None).await;
                self.events.publish_typed(
                    TOPIC_MC_PROCESS_STATE,
                    &McProcessStateEvent {
                        run_id: run_id.clone(),
                        instance_id: instance_id.to_string(),
                        state: RunState::Exited,
                        exit_code: None,
                        message: Some(format!("failed to spawn process: {err}")),
                    },
                );
                return Err(DmcError::internal(format!(
                    "failed to spawn {}: {err}",
                    spec.program.display()
                )));
            }
        };

        let pid = child.id().unwrap_or(0);
        let proc_start_time_ns = query_proc_start_time_ns(pid);

        // Step 3: Record RUNNING with OS PID + process start time.
        hook.on_running(&run_id, pid, proc_start_time_ns).await?;
        self.events.publish_typed(
            TOPIC_MC_PROCESS_STATE,
            &McProcessStateEvent {
                run_id: run_id.clone(),
                instance_id: instance_id.to_string(),
                state: RunState::Running,
                exit_code: None,
                message: None,
            },
        );

        let (kill_tx, mut kill_rx) = tokio::sync::oneshot::channel::<Duration>();
        {
            let mut active = self.active.lock().await;
            active.insert(
                run_id.clone(),
                ManagedProcessEntry {
                    pid,
                    kill_tx: Some(kill_tx),
                },
            );
        }

        // Step 4: Spawn stdout/stderr reader + 50ms redacted log batcher + exit watcher.
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let (line_tx, mut line_rx) = mpsc::channel::<String>(1024);

        if let Some(out) = stdout {
            let tx = line_tx.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(out).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    if tx.send(line).await.is_err() {
                        break;
                    }
                }
            });
        }
        if let Some(err) = stderr {
            let tx = line_tx.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(err).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    if tx.send(line).await.is_err() {
                        break;
                    }
                }
            });
        }
        drop(line_tx);

        let events = self.events.clone();
        let active_map = Arc::clone(&self.active);
        let run_id_bg = run_id.clone();
        let instance_id_bg = instance_id.to_string();
        let log_file_bg = log_file.clone();

        tokio::spawn(async move {
            let mut file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&log_file_bg)
                .await
                .ok();

            let mut batch: Vec<String> = Vec::with_capacity(LOG_BATCH_MAX_LINES);
            let mut seq: u64 = 0;
            let mut ticker = tokio::time::interval(LOG_BATCH_INTERVAL);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

            let mut log_closed = false;
            let mut exit_code: Option<i32> = None;
            let mut child_exited = false;

            loop {
                if child_exited && log_closed {
                    break;
                }

                tokio::select! {
                    maybe_line = line_rx.recv(), if !log_closed => {
                        match maybe_line {
                            Some(raw_line) => {
                                let scrubbed = scrub_line(&raw_line, &secrets_to_scrub, &redactor);
                                if let Some(ref mut f) = file {
                                    let _ = f.write_all(scrubbed.as_bytes()).await;
                                    let _ = f.write_all(b"\n").await;
                                }
                                batch.push(scrubbed);
                                if batch.len() >= LOG_BATCH_MAX_LINES {
                                    flush_log_batch(&events, &run_id_bg, &mut seq, &mut batch, &mut file).await;
                                }
                            }
                            None => {
                                log_closed = true;
                                flush_log_batch(&events, &run_id_bg, &mut seq, &mut batch, &mut file).await;
                            }
                        }
                    }
                    _ = ticker.tick(), if !batch.is_empty() => {
                        flush_log_batch(&events, &run_id_bg, &mut seq, &mut batch, &mut file).await;
                    }
                    status_res = child.wait(), if !child_exited => {
                        exit_code = status_res.ok().and_then(|s| s.code());
                        child_exited = true;
                    }
                    Ok(grace) = &mut kill_rx, if !child_exited => {
                        send_graceful_terminate(pid);
                        match tokio::time::timeout(grace, child.wait()).await {
                            Ok(status_res) => {
                                exit_code = status_res.ok().and_then(|s| s.code());
                                child_exited = true;
                            }
                            Err(_) => {
                                let _ = child.kill().await;
                                exit_code = child.wait().await.ok().and_then(|s| s.code());
                                child_exited = true;
                            }
                        }
                    }
                }
            }

            flush_log_batch(&events, &run_id_bg, &mut seq, &mut batch, &mut file).await;
            {
                let mut active = active_map.lock().await;
                active.remove(&run_id_bg);
            }

            let _ = hook.on_exited(&run_id_bg, exit_code).await;
            events.publish_typed(
                TOPIC_MC_PROCESS_STATE,
                &McProcessStateEvent {
                    run_id: run_id_bg,
                    instance_id: instance_id_bg,
                    state: RunState::Exited,
                    exit_code,
                    message: None,
                },
            );
        });

        Ok(LaunchHandle {
            run_id,
            instance_id: instance_id.to_string(),
            pid,
            log_file,
            started_at,
        })
    }

    /// Gracefully stops a running process (SIGTERM -> force kill after `grace_timeout`).
    pub async fn stop_run(&self, run_id: &str, grace_timeout: Duration) -> DmcResult<()> {
        let (pid, kill_tx) = {
            let mut active = self.active.lock().await;
            let entry = active.get_mut(run_id).ok_or_else(|| {
                DmcError::process_not_found(format!("no active run found for '{run_id}'"))
            })?;
            (entry.pid, entry.kill_tx.take())
        };

        if let Some(tx) = kill_tx {
            let _ = tx.send(grace_timeout);
            Ok(())
        } else {
            send_graceful_terminate(pid);
            Ok(())
        }
    }

    /// Returns currently tracked live run IDs.
    pub async fn active_run_ids(&self) -> Vec<String> {
        self.active.lock().await.keys().cloned().collect()
    }
}

fn scrub_line(raw: &str, secrets: &[String], redactor: &LogRedactorFn) -> String {
    let mut line = redactor(raw);
    for secret in secrets {
        if !secret.is_empty() && line.contains(secret) {
            line = line.replace(secret, "<REDACTED:mc_token>");
        }
    }
    line
}

async fn flush_log_batch(
    events: &EventBus,
    run_id: &str,
    seq: &mut u64,
    batch: &mut Vec<String>,
    file: &mut Option<tokio::fs::File>,
) {
    if let Some(ref mut f) = file {
        let _ = f.flush().await;
    }
    if batch.is_empty() {
        return;
    }
    *seq += 1;
    let lines = std::mem::take(batch);
    events.publish_typed(
        TOPIC_MC_LOG_BATCH,
        &McLogBatch {
            run_id: run_id.to_string(),
            seq: *seq,
            dropped_frames: 0,
            lines,
        },
    );
}

fn send_graceful_terminate(pid: u32) {
    if pid == 0 {
        return;
    }
    let mut sys = System::new();
    let sys_pid = Pid::from_u32(pid);
    sys.refresh_processes(ProcessesToUpdate::Some(&[sys_pid]), true);
    if let Some(proc_ref) = sys.process(sys_pid) {
        if proc_ref.kill_with(Signal::Term).is_none() {
            let _ = proc_ref.kill();
        }
    }
}

fn query_proc_start_time_ns(pid: u32) -> Option<i64> {
    if pid == 0 {
        return None;
    }
    let mut sys = System::new();
    let sys_pid = Pid::from_u32(pid);
    sys.refresh_processes(ProcessesToUpdate::Some(&[sys_pid]), true);
    sys.process(sys_pid)
        .map(|p| (p.start_time() as i64).saturating_mul(1_000_000_000))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{GameSpec, LoaderKind, TargetArch};

    fn sample_instance(
        mc_version: &str,
        extra_jvm: Vec<String>,
        quick_play: &str,
    ) -> InstanceConfig {
        let mut cfg = InstanceConfig::new(
            "inst_test",
            "Test Pack",
            "2026-11-24T10:00:00Z",
            GameSpec {
                mc_version: mc_version.to_string(),
                loader: LoaderKind::Vanilla,
                loader_version: String::new(),
            },
        );
        cfg.runtime.extra_jvm_args = extra_jvm;
        cfg.runtime.quick_play_server = quick_play.to_string();
        cfg
    }

    fn sample_version(mc_version: &str, include_osx_first_thread: bool) -> VersionJson {
        let jvm_first = if include_osx_first_thread {
            r#"{ "rules": [{ "action": "allow", "os": { "name": "osx" } }], "value": "-XstartOnFirstThread" },"#
        } else {
            ""
        };
        let json = format!(
            r#"{{
                "id": "{mc_version}",
                "mainClass": "net.minecraft.client.main.Main",
                "assets": "17",
                "arguments": {{
                    "jvm": [{jvm_first} "-cp", "${{classpath}}"],
                    "game": ["--username", "${{auth_player_name}}", "--accessToken", "${{auth_access_token}}"]
                }}
            }}"#
        );
        serde_json::from_str(&json).expect("parse version")
    }

    fn sample_auth() -> LaunchAuthTokens {
        LaunchAuthTokens {
            username: "Alex".to_string(),
            uuid: "00000000-0000-0000-0000-000000000002".to_string(),
            access_token: "super_secret_mc_jwt_token_value".to_string(),
            user_type: "msa".to_string(),
            extra_jvm_args: vec![
                "-javaagent:/pool/tools/authlib-injector.jar=https://skin.example".to_string(),
            ],
        }
    }

    #[test]
    fn macos_adds_start_on_first_thread_once_and_never_leaks_token_in_debug() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let pool = SharedPool::from_data_root(tmp.path());
        let auth = sample_auth();

        // Case 1: manifest lacks -XstartOnFirstThread -> auto-added on macOS.
        let inst = sample_instance("1.21.1", vec![], "play.example.net:25565");
        let ver_without = sample_version("1.21.1", false);
        let cmd1 = build_launch_command(&LaunchBuildInput {
            instance: &inst,
            game_dir: tmp.path(),
            is_clone: false,
            java_path: PathBuf::from("/usr/bin/java"),
            pool: &pool,
            version: &ver_without,
            loader_patch: None,
            auth: &auth,
            host: HostPlatform::new(HostOs::MacOs, TargetArch::Arm64),
            system_total_memory_mb: Some(16_384),
            quick_play_override: None,
        })
        .expect("build launch cmd");

        assert_eq!(
            cmd1.args
                .iter()
                .filter(|a| a.as_str() == "-XstartOnFirstThread")
                .count(),
            1
        );
        assert!(cmd1.args.contains(&"--quickPlayMultiplayer".to_string()));
        assert!(cmd1.args.contains(&"play.example.net:25565".to_string()));

        // Debug representation must redact the token!
        let debug_str = format!("{cmd1:?}");
        assert!(!debug_str.contains("super_secret_mc_jwt_token_value"));
        assert!(debug_str.contains("<REDACTED:mc_token>"));

        // Case 2: manifest + user already have -XstartOnFirstThread -> not duplicated.
        let ver_with = sample_version("1.21.1", true);
        let cmd2 = build_launch_command(&LaunchBuildInput {
            instance: &inst,
            game_dir: tmp.path(),
            is_clone: false,
            java_path: PathBuf::from("/usr/bin/java"),
            pool: &pool,
            version: &ver_with,
            loader_patch: None,
            auth: &auth,
            host: HostPlatform::new(HostOs::MacOs, TargetArch::Arm64),
            system_total_memory_mb: Some(16_384),
            quick_play_override: None,
        })
        .expect("build launch cmd with existing flag");
        assert_eq!(
            cmd2.args
                .iter()
                .filter(|a| a.as_str() == "-XstartOnFirstThread")
                .count(),
            1
        );
    }

    #[test]
    fn quick_play_switches_between_modern_and_legacy_flags_and_windows_adds_utf8() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let pool = SharedPool::from_data_root(tmp.path());
        let auth = sample_auth();

        let inst_legacy = sample_instance("1.18.2", vec![], "mc.old.org:25570");
        let ver_legacy = sample_version("1.18.2", false);
        let cmd_legacy = build_launch_command(&LaunchBuildInput {
            instance: &inst_legacy,
            game_dir: tmp.path(),
            is_clone: false,
            java_path: PathBuf::from("java.exe"),
            pool: &pool,
            version: &ver_legacy,
            loader_patch: None,
            auth: &auth,
            host: HostPlatform::new(HostOs::Windows, TargetArch::X86_64),
            system_total_memory_mb: Some(8_192),
            quick_play_override: None,
        })
        .expect("build legacy win cmd");

        assert!(cmd_legacy
            .args
            .contains(&"-Dfile.encoding=UTF-8".to_string()));
        assert!(!cmd_legacy
            .args
            .contains(&"--quickPlayMultiplayer".to_string()));
        assert!(cmd_legacy.args.contains(&"--server".to_string()));
        assert!(cmd_legacy.args.contains(&"mc.old.org".to_string()));
        assert!(cmd_legacy.args.contains(&"--port".to_string()));
        assert!(cmd_legacy.args.contains(&"25570".to_string()));
    }

    struct RecordingHook {
        events: Mutex<Vec<String>>,
    }

    impl RecordingHook {
        fn new() -> Self {
            Self {
                events: Mutex::new(Vec::new()),
            }
        }
    }

    #[async_trait]
    impl RunLifecycleHook for RecordingHook {
        async fn on_starting(&self, record: &ActiveRunRecord) -> DmcResult<()> {
            assert_eq!(record.state, RunState::Starting);
            assert!(record.pid.is_none());
            self.events.lock().await.push("STARTING".to_string());
            Ok(())
        }

        async fn on_running(
            &self,
            _run_id: &str,
            pid: u32,
            _proc_start_time_ns: Option<i64>,
        ) -> DmcResult<()> {
            assert!(pid > 0);
            self.events.lock().await.push(format!("RUNNING:{pid}"));
            Ok(())
        }

        async fn on_exited(&self, _run_id: &str, exit_code: Option<i32>) -> DmcResult<()> {
            self.events
                .lock()
                .await
                .push(format!("EXITED:{exit_code:?}"));
            Ok(())
        }
    }

    #[tokio::test]
    async fn spawns_process_orders_starting_running_exited_and_redacts_logs() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let bus = EventBus::default();
        let mut rx = bus.subscribe();
        let launcher = ProcessLauncher::new(bus);
        let hook = Arc::new(RecordingHook::new());

        let secret = "tok_live_top_secret_42";
        #[cfg(unix)]
        let spec = LaunchCommandSpec {
            program: PathBuf::from("/bin/sh"),
            args: vec![
                "-c".to_string(),
                format!("echo 'booting --accessToken {secret}'; sleep 0.08; echo 'ready'"),
            ],
            working_dir: tmp.path().to_path_buf(),
            env: BTreeMap::new(),
        };
        #[cfg(windows)]
        let spec = LaunchCommandSpec {
            program: PathBuf::from("cmd"),
            args: vec![
                "/C".to_string(),
                format!("echo booting --accessToken {secret} & echo ready"),
            ],
            working_dir: tmp.path().to_path_buf(),
            env: BTreeMap::new(),
        };

        let redactor: LogRedactorFn = Arc::new(|line: &str| line.to_string());
        let handle = launcher
            .spawn_process(
                "inst_smoke",
                None,
                &spec,
                vec![secret.to_string()],
                redactor,
                hook.clone(),
            )
            .await
            .expect("spawn test process");

        assert!(handle.pid > 0);

        // Wait until process exits and observe log batch + process state events.
        let mut saw_log_batch = false;
        let mut saw_exited = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline && (!saw_log_batch || !saw_exited) {
            if let Ok(Ok(env)) = tokio::time::timeout(Duration::from_millis(200), rx.recv()).await {
                if env.topic == TOPIC_MC_LOG_BATCH {
                    let batch: McLogBatch =
                        serde_json::from_value(env.payload).expect("parse McLogBatch");
                    for line in &batch.lines {
                        assert!(
                            !line.contains(secret),
                            "secret leaked into EventBus log batch"
                        );
                    }
                    saw_log_batch = true;
                } else if env.topic == TOPIC_MC_PROCESS_STATE {
                    let st: McProcessStateEvent =
                        serde_json::from_value(env.payload).expect("parse McProcessStateEvent");
                    if st.state == RunState::Exited {
                        saw_exited = true;
                    }
                }
            }
        }

        assert!(saw_log_batch, "expected at least one 50ms McLogBatch event");
        assert!(saw_exited, "expected EXITED McProcessStateEvent");

        let recorded = hook.events.lock().await.clone();
        assert_eq!(recorded.len(), 3);
        assert_eq!(recorded[0], "STARTING");
        assert!(recorded[1].starts_with("RUNNING:"));
        assert_eq!(recorded[2], "EXITED:Some(0)");

        let log_contents = std::fs::read_to_string(&handle.log_file).expect("read persisted log");
        assert!(
            !log_contents.contains(secret),
            "secret leaked into log file"
        );
        assert!(log_contents.contains("<REDACTED:mc_token>"));
        assert!(log_contents.contains("ready"));
    }

    #[tokio::test]
    async fn stop_run_terminates_sleeping_process_gracefully() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let bus = EventBus::default();
        let mut rx = bus.subscribe();
        let launcher = ProcessLauncher::new(bus);
        let hook = Arc::new(RecordingHook::new());

        #[cfg(unix)]
        let spec = LaunchCommandSpec {
            program: PathBuf::from("/bin/sleep"),
            args: vec!["15".to_string()],
            working_dir: tmp.path().to_path_buf(),
            env: BTreeMap::new(),
        };
        #[cfg(windows)]
        let spec = LaunchCommandSpec {
            program: PathBuf::from("ping"),
            args: vec!["-n".to_string(), "15".to_string(), "127.0.0.1".to_string()],
            working_dir: tmp.path().to_path_buf(),
            env: BTreeMap::new(),
        };

        let redactor: LogRedactorFn = Arc::new(|line: &str| line.to_string());
        let handle = launcher
            .spawn_process("inst_stop", None, &spec, vec![], redactor, hook.clone())
            .await
            .expect("spawn sleeping process");

        assert!(launcher.active_run_ids().await.contains(&handle.run_id));

        launcher
            .stop_run(&handle.run_id, Duration::from_millis(300))
            .await
            .expect("send graceful stop");

        let mut saw_exited = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline && !saw_exited {
            if let Ok(Ok(env)) = tokio::time::timeout(Duration::from_millis(200), rx.recv()).await {
                if env.topic == TOPIC_MC_PROCESS_STATE {
                    let st: McProcessStateEvent =
                        serde_json::from_value(env.payload).expect("parse McProcessStateEvent");
                    if st.run_id == handle.run_id && st.state == RunState::Exited {
                        saw_exited = true;
                    }
                }
            }
        }

        assert!(saw_exited, "expected EXITED state after stop_run");
        assert!(launcher.active_run_ids().await.is_empty());

        let recorded = hook.events.lock().await.clone();
        assert_eq!(recorded.len(), 3);
        assert_eq!(recorded[0], "STARTING");
        assert!(recorded[1].starts_with("RUNNING:"));
        assert!(recorded[2].starts_with("EXITED:"));
    }
}
