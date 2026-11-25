//! 跨平台 Minecraft JVM 启动命令行拼装器（自动内存计算、macOS 主线程参数、Windows UTF-8、Quick Play 与脱敏 `Debug`）。
//! Cross-platform Minecraft JVM command-line builder with token-redacted `Debug` formatting.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};

use sysinfo::System;

use crate::error::DmcResult;
use crate::java::matcher::parse_mc_version_tuple;
use crate::java::platform::{HostOs, HostPlatform};
use crate::mc::manifest::{maven_coord_to_rel_path, RuleContext, VersionJson};
use crate::mc::pool::SharedPool;
use crate::types::{InstanceConfig, LaunchAuthTokens, LoaderProfilePatch, MemoryMode};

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
            (!configured.is_empty()).then_some(configured)
        });
    if quick_play_target.is_some() && supports_modern_quick_play(&input.instance.game.mc_version) {
        rule_ctx = rule_ctx.with_feature("is_quick_play_multiplayer", true);
    }

    // 1. Assemble deduplicated classpath (skipping native-only classifier entries).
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
        let rel_opt = match &lib.downloads {
            Some(downloads) => match &downloads.artifact {
                Some(artifact) => match &artifact.path {
                    Some(p) if !p.is_empty() => Some(p.clone()),
                    _ => Some(maven_coord_to_rel_path(&lib.name)?),
                },
                None if downloads.classifiers.is_empty() && lib.natives.is_empty() => {
                    Some(maven_coord_to_rel_path(&lib.name)?)
                }
                None => None,
            },
            None => Some(maven_coord_to_rel_path(&lib.name)?),
        };
        if let Some(rel) = rel_opt {
            push_cp(input.pool.library_path(&rel));
        }
    }
    push_cp(input.pool.client_jar_path(&input.version.id));
    let classpath = cp_entries.join(cp_sep);

    // 2. Placeholder substitution map.
    let natives_dir = input.game_dir.join(".dmc").join("natives");
    let natives_dir_str = natives_dir.to_string_lossy().into_owned();
    let asset_index_id = input
        .version
        .asset_index
        .as_ref()
        .map(|a| a.id.as_str())
        .or(input.version.assets.as_deref())
        .unwrap_or("legacy");
    let version_type = input.version.version_type.as_deref().unwrap_or("release");

    let mut vars: BTreeMap<&str, String> = BTreeMap::new();
    vars.insert("${natives_directory}", natives_dir_str.clone());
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

    let manifest_jvm = input.version.resolved_jvm_args(&rule_ctx);
    let has_manifest_jvm = !manifest_jvm.is_empty();
    for raw in manifest_jvm {
        jvm_args.push(substitute_vars(&raw, &vars));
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

    // Legacy manifests (<= 1.12.2) omit `arguments.jvm` and require `-Djava.library.path` for LWJGL.
    if !has_manifest_jvm
        && !jvm_args
            .iter()
            .any(|a| a.starts_with("-Djava.library.path="))
    {
        jvm_args.push(format!("-Djava.library.path={natives_dir_str}"));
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

    let has_cp_flag = jvm_args
        .iter()
        .any(|a| matches!(a.as_str(), "-cp" | "-classpath" | "--class-path"));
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

/// Single-pass `${...}` placeholder expander (prevents second-order expansion of user values).
pub(crate) fn substitute_vars(template: &str, vars: &BTreeMap<&str, String>) -> String {
    if !template.contains("${") {
        return template.to_string();
    }
    let mut out = String::with_capacity(template.len() + 32);
    let mut rest = template;
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let after_dollar = &rest[start..];
        if let Some(end_brace) = after_dollar.find('}') {
            let token = &after_dollar[..=end_brace];
            if let Some(replacement) = vars.get(token) {
                out.push_str(replacement);
            } else {
                out.push_str(token);
            }
            rest = &after_dollar[end_brace + 1..];
        } else {
            out.push_str(after_dollar);
            return out;
        }
    }
    out.push_str(rest);
    out
}

/// Splits a Minecraft server address into `(host, port)`, supporting `[ipv6]:port` and bare IPv6.
pub(crate) fn split_host_port(server: &str) -> (&str, u16) {
    let trimmed = server.trim();
    if let Some(after_bracket) = trimmed.strip_prefix('[') {
        if let Some((ipv6_host, rest)) = after_bracket.split_once(']') {
            if let Some(port_str) = rest.strip_prefix(':') {
                if let Ok(port) = port_str.parse::<u16>() {
                    return (ipv6_host, port);
                }
            }
            return (ipv6_host, 25565);
        }
    }
    // Unbracketed multi-colon strings are bare IPv6 literals (e.g. `::1`, `2001:db8::1`).
    if trimmed.bytes().filter(|&b| b == b':').count() > 1 {
        return (trimmed, 25565);
    }
    if let Some((host, port_str)) = trimmed.split_once(':') {
        if let Ok(port) = port_str.parse::<u16>() {
            return (host, port);
        }
    }
    (trimmed, 25565)
}
