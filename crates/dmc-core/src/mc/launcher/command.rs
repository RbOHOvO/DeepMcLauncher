//! 跨平台 Minecraft JVM 启动命令行拼装器（自动内存、macOS 首线程、Windows UTF-8、Quick Play 与脱敏 `Debug`）。
//! 将版本清单、加载器补丁、凭据与实例运行参数组合为进程启动规格，处理旧清单补参、原生库过滤与单遍防注入变量替换。

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};

use super::jvm_options::{compose_jvm_options, launch_rules, substitute_vars};
use crate::error::DmcResult;
use crate::java::matcher::parse_mc_version_tuple;
use crate::java::platform::{cached_total_memory_mb, HostOs, HostPlatform};
use crate::mc::macos_jna::resolve_library_or_macos_jna as resolve_lib;
use crate::mc::manifest::{maven_coord_to_rel_path, VersionJson};
use crate::mc::pool::SharedPool;
use crate::mc::rules::maven_coord_identity_key;
use crate::types::{InstanceConfig, LaunchAuthTokens, LoaderProfilePatch};

/// 完整的跨平台启动命令规格；自定义 `Debug` 会自动遮蔽 `--accessToken` 与环境变量值（INV-04）。
#[derive(Clone, PartialEq, Eq)]
pub struct LaunchCommandSpec {
    /// 目标 `java` / `java.exe` 可执行文件绝对路径。
    pub program: PathBuf,
    /// 传给 JVM 的完整参数序列（JVM 参数 + 主类 + 游戏参数）。
    pub args: Vec<String>,
    /// 游戏运行工作目录（正式实例或隔离副本的 `game_dir`）。
    pub working_dir: PathBuf,
    /// 附加子进程环境变量映射。
    pub env: BTreeMap<String, String>,
}

impl fmt::Debug for LaunchCommandSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // 严禁任何日志或错误上下文意外打印明文 `--accessToken`，统一替换为标准脱敏标记。
        let mut redacted_args = Vec::with_capacity(self.args.len());
        let mut redact_next = false;
        for arg in &self.args {
            if redact_next {
                redacted_args.push("<REDACTED:mc_token>");
                redact_next = false;
            } else if arg == "--accessToken" {
                redacted_args.push(arg.as_str());
                redact_next = true;
            } else if arg.starts_with("--accessToken=") {
                redacted_args.push("--accessToken=<REDACTED:mc_token>");
            } else {
                redacted_args.push(arg.as_str());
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

/// 拼装完整 Minecraft JVM 启动命令行所需的全部上下文输入。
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
    /// 全局默认 JVM 最大堆内存（MiB，`None` 或 `< 512` 时回退自动匹配）。
    pub global_memory_mb: Option<u32>,
    /// 覆盖版本设置的快速加入服务器。
    pub quick_play_override: Option<&'a str>,
    /// 启动后直接进入指定单人世界目录名（MC 1.20+ `--quickPlaySingleplayer`，优先于直连服务器）。
    pub quick_play_singleplayer: Option<&'a str>,
}

/// 按宿主机物理总内存计算安全的自动 JVM 最大堆内存（MiB，区间 `1024..=8192`）。
pub fn compute_auto_memory_mb(total_system_mb: u64) -> u32 {
    match total_system_mb {
        0..=4096 => 1536,
        4097..=8192 => 3072,
        8193..=16_384 => 4096,
        _ => 6144,
    }
}

/// 判断指定 Minecraft 版本是否支持 1.20+ 现代 `--quickPlayMultiplayer` 直连参数（兼容 `26.1+` 新年份版）。
pub fn supports_modern_quick_play(mc_version: &str) -> bool {
    match parse_mc_version_tuple(mc_version) {
        Some((major, minor, _)) => major >= 2 || (major == 1 && minor >= 20),
        None => true,
    }
}

/// 组装跨平台 Minecraft JVM 启动命令（默认原生库目录为 `<game_dir>/.dmc/natives`）。
pub fn build_launch_command(input: &LaunchBuildInput<'_>) -> DmcResult<LaunchCommandSpec> {
    build_launch_command_with_natives_dir(input, None)
}

/// 组装跨平台 Minecraft JVM 启动命令，支持传入可选 per-run 原生库隔离目录覆写 `${natives_directory}`。
pub fn build_launch_command_with_natives_dir(
    input: &LaunchBuildInput<'_>,
    natives_dir_override: Option<&Path>,
) -> DmcResult<LaunchCommandSpec> {
    let modern_qp = supports_modern_quick_play(&input.instance.game.mc_version);
    let quick_play_world = input
        .quick_play_singleplayer
        .map(str::trim)
        .filter(|s| !s.is_empty() && modern_qp);
    let quick_play_target = if quick_play_world.is_some() {
        None
    } else {
        input
            .quick_play_override
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                let configured = input.instance.runtime.quick_play_server.trim();
                (!configured.is_empty()).then_some(configured)
            })
    };
    let rule_ctx = launch_rules(
        &input.instance.runtime,
        input.host,
        quick_play_world.is_some(),
        modern_qp && quick_play_target.is_some(),
    );

    // 1. 拼装去重后的类路径（加载器库优先于原版库并按 Maven `group:artifact:classifier:ext` 覆盖同库旧版，
    //    同时跳过仅含 `classifiers`/`natives` 的纯原生库条目）。
    let cp_sep = match input.host.os {
        HostOs::Windows => ";",
        HostOs::MacOs | HostOs::Linux => ":",
    };
    let mut cp_entries: Vec<String> = Vec::new();
    let mut seen_cp: BTreeSet<String> = BTreeSet::new();
    let mut seen_coords: BTreeSet<String> = BTreeSet::new();
    let mut push_cp = |path: PathBuf, coord: Option<&str>| {
        if let Some(key) = coord.and_then(maven_coord_identity_key) {
            if !seen_coords.insert(key) {
                return;
            }
        }
        let s = path.to_string_lossy().into_owned();
        if seen_cp.insert(s.clone()) {
            cp_entries.push(s);
        }
    };

    if let Some(patch) = input.loader_patch {
        for lib in &patch.libraries {
            let p = resolve_lib(input.host, input.pool, &lib.name, || {
                input.pool.loader_library_path(&lib.path)
            })?;
            push_cp(p, Some(&lib.name));
        }
    }
    for lib in input.version.active_libraries(&rule_ctx) {
        // 排除无 `artifact` 的纯原生库条目（仅用于解压 `.dll`/`.dylib`/`.so`）。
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
            let p = resolve_lib(input.host, input.pool, &lib.name, || {
                input.pool.library_path(&rel)
            })?;
            push_cp(p, Some(&lib.name));
        }
    }
    push_cp(input.pool.client_jar_path(&input.version.id)?, None);
    let classpath = cp_entries.join(cp_sep);

    // 2. 构建标准 Mojang `${...}` 模板变量表。
    let natives_dir = natives_dir_override
        .map(Path::to_path_buf)
        .unwrap_or_else(|| input.game_dir.join(".dmc").join("natives"));
    let natives_dir_str = natives_dir.to_string_lossy();
    let asset_index_id = input
        .version
        .asset_index
        .as_ref()
        .map(|a| a.id.as_str())
        .or(input.version.assets.as_deref())
        .unwrap_or("legacy");
    let version_type = input.version.version_type.as_deref().unwrap_or("release");

    let lib_dir = input.pool.libraries_dir();
    let assets_dir = input.pool.assets_dir();
    let lib_dir = lib_dir.to_string_lossy();
    let game_dir = input.game_dir.to_string_lossy();
    let assets_dir = assets_dir.to_string_lossy();
    let res_w = input.instance.runtime.window_width.to_string();
    let res_h = input.instance.runtime.window_height.to_string();

    let mut vars: BTreeMap<&str, &str> = BTreeMap::from([
        ("${natives_directory}", natives_dir_str.as_ref()),
        ("${launcher_name}", "DeepMinecraft"),
        ("${launcher_version}", env!("CARGO_PKG_VERSION")),
        ("${classpath}", classpath.as_str()),
        ("${library_directory}", lib_dir.as_ref()),
        ("${classpath_separator}", cp_sep),
        ("${auth_player_name}", input.auth.username.as_str()),
        ("${version_name}", input.version.id.as_str()),
        ("${game_directory}", game_dir.as_ref()),
        ("${assets_root}", assets_dir.as_ref()),
        ("${assets_index_name}", asset_index_id),
        ("${auth_uuid}", input.auth.uuid.as_str()),
        ("${auth_access_token}", input.auth.access_token.as_str()),
        ("${user_type}", input.auth.user_type.as_str()),
        ("${version_type}", version_type),
        (
            "${clientid}",
            input.auth.client_id.as_deref().unwrap_or("0"),
        ),
        ("${auth_xuid}", input.auth.xuid.as_deref().unwrap_or("0")),
        ("${resolution_width}", res_w.as_str()),
        ("${resolution_height}", res_h.as_str()),
    ]);
    if let Some(world) = quick_play_world {
        vars.insert("${quickPlaySingleplayer}", world);
    } else if let Some(server) = quick_play_target {
        vars.insert("${quickPlayMultiplayer}", server);
    }

    // 3. Build JVM arguments.
    let manifest_jvm = input.version.resolved_jvm_args(&rule_ctx);
    let has_manifest_jvm = !manifest_jvm.is_empty();
    let mut jvm_args = compose_jvm_options(
        &input.instance.runtime,
        input.global_memory_mb,
        input.system_total_memory_mb.or_else(cached_total_memory_mb),
        &manifest_jvm,
        input.loader_patch,
        &input.auth.extra_jvm_args,
        &vars,
    );

    // 老版清单（`MC <= 1.12.2`）不含 `arguments.jvm`，补 `-Djava.library.path`。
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
    if matches!(input.host.os, HostOs::MacOs)
        && !jvm_args.iter().any(|a| a == "-XstartOnFirstThread")
    {
        jvm_args.insert(0, "-XstartOnFirstThread".into());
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

    if let Some(world) = quick_play_world {
        if !game_args.iter().any(|a| a == "--quickPlaySingleplayer") {
            game_args.extend(["--quickPlaySingleplayer".into(), world.into()]);
        }
    } else if let Some(server) = quick_play_target {
        if modern_qp && !game_args.iter().any(|a| a == "--quickPlayMultiplayer") {
            game_args.extend(["--quickPlayMultiplayer".into(), server.into()]);
        } else if !modern_qp && !game_args.iter().any(|a| a == "--server") {
            let (host, port) = split_host_port(server);
            game_args.extend([
                "--server".into(),
                host.into(),
                "--port".into(),
                port.to_string(),
            ]);
        }
    }

    if !jvm_args
        .iter()
        .any(|a| matches!(a.as_str(), "-cp" | "-classpath" | "--class-path"))
    {
        jvm_args.extend(["-cp".into(), classpath]);
    }

    if input.host.os == HostOs::Windows {
        jvm_args.retain(|arg| arg != "-Dfile.encoding" && !arg.starts_with("-Dfile.encoding="));
        jvm_args.push("-Dfile.encoding=UTF-8".into());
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

/// 拆分服务器地址为 `(host, port)`，兼容 `[ipv6]:port`、裸 IPv6 与默认 25565 端口。
pub(crate) fn split_host_port(server: &str) -> (&str, u16) {
    let trimmed = server.trim();
    if let Some((host, rest)) = trimmed.strip_prefix('[').and_then(|s| s.split_once(']')) {
        let port = rest
            .strip_prefix(':')
            .and_then(|p| p.parse().ok())
            .unwrap_or(25565);
        return (host, port);
    }
    if trimmed.bytes().filter(|&b| b == b':').count() > 1 {
        return (trimmed, 25565);
    }
    if let Some((host, port)) = trimmed
        .split_once(':')
        .and_then(|(h, p)| p.parse::<u16>().ok().map(|port| (h, port)))
    {
        return (host, port);
    }
    (trimmed, 25565)
}
