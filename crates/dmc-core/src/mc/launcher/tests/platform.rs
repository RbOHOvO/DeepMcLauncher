//! Platform-specific arguments, memory settings and quick play options.

use super::*;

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
        global_memory_mb: None,
        quick_play_override: None,
        quick_play_singleplayer: None,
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
        global_memory_mb: None,
        quick_play_override: None,
        quick_play_singleplayer: None,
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
fn memory_mode_global_inherits_config_or_falls_back_to_auto() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let pool = SharedPool::from_data_root(tmp.path());
    let auth = sample_auth();
    let ver = sample_version("1.21.4", false);

    let mut inst = sample_instance("1.21.4", vec![], "");
    inst.runtime.memory_mode = crate::types::MemoryMode::Global;
    inst.runtime.max_memory_mb = 2048;

    let with_global = build_launch_command(&LaunchBuildInput {
        instance: &inst,
        game_dir: tmp.path(),
        is_clone: false,
        java_path: PathBuf::from("/usr/bin/java"),
        pool: &pool,
        version: &ver,
        loader_patch: None,
        auth: &auth,
        host: HostPlatform::new(HostOs::Linux, TargetArch::X86_64),
        system_total_memory_mb: Some(16_384),
        global_memory_mb: Some(8192),
        quick_play_override: None,
        quick_play_singleplayer: None,
    })
    .expect("global memory launch");
    assert!(with_global.args.contains(&"-Xmx8192M".to_string()));

    let with_auto_global = build_launch_command(&LaunchBuildInput {
        instance: &inst,
        game_dir: tmp.path(),
        is_clone: false,
        java_path: PathBuf::from("/usr/bin/java"),
        pool: &pool,
        version: &ver,
        loader_patch: None,
        auth: &auth,
        host: HostPlatform::new(HostOs::Linux, TargetArch::X86_64),
        system_total_memory_mb: Some(16_384),
        global_memory_mb: None,
        quick_play_override: None,
        quick_play_singleplayer: None,
    })
    .expect("global auto fallback launch");
    assert!(with_auto_global.args.contains(&"-Xmx4096M".to_string()));
}

#[test]
fn quick_play_switches_between_modern_and_legacy_flags_and_windows_adds_utf8() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let pool = SharedPool::from_data_root(tmp.path());
    let auth = sample_auth();

    let inst_legacy = sample_instance(
        "1.18.2",
        vec!["-Dfile.encoding=GBK".into()],
        "mc.old.org:25570",
    );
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
        global_memory_mb: None,
        quick_play_override: None,
        quick_play_singleplayer: None,
    })
    .expect("build legacy win cmd");

    let main_index = cmd_legacy
        .args
        .iter()
        .position(|a| a == &ver_legacy.main_class)
        .unwrap();
    assert_eq!(cmd_legacy.args[main_index - 1], "-Dfile.encoding=UTF-8");
    assert_eq!(
        cmd_legacy
            .args
            .iter()
            .filter(|a| a.starts_with("-Dfile.encoding="))
            .count(),
        1
    );
    assert!(!cmd_legacy
        .args
        .contains(&"--quickPlayMultiplayer".to_string()));
    assert!(cmd_legacy.args.contains(&"--server".to_string()));
    assert!(cmd_legacy.args.contains(&"mc.old.org".to_string()));
    assert!(cmd_legacy.args.contains(&"--port".to_string()));
    assert!(cmd_legacy.args.contains(&"25570".to_string()));

    // Case 3: MC 1.21.1 单人存档直进（--quickPlaySingleplayer 优先于直连服务器；MC 1.18.2 自动忽略）
    let inst_modern = sample_instance("1.21.1", vec![], "mc.modern.org:25565");
    let ver_modern = sample_version("1.21.1", true);
    let cmd_sp = build_launch_command(&LaunchBuildInput {
        instance: &inst_modern,
        game_dir: tmp.path(),
        is_clone: false,
        java_path: PathBuf::from("/usr/bin/java"),
        pool: &pool,
        version: &ver_modern,
        loader_patch: None,
        auth: &auth,
        host: HostPlatform::new(HostOs::MacOs, TargetArch::Arm64),
        system_total_memory_mb: Some(16_384),
        global_memory_mb: None,
        quick_play_override: None,
        quick_play_singleplayer: Some("MyWorld"),
    })
    .expect("build quickPlaySingleplayer cmd");
    assert!(cmd_sp.args.contains(&"--quickPlaySingleplayer".to_string()));
    assert!(cmd_sp.args.contains(&"MyWorld".to_string()));
    assert!(!cmd_sp.args.contains(&"--quickPlayMultiplayer".to_string()));

    let cmd_sp_legacy = build_launch_command(&LaunchBuildInput {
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
        global_memory_mb: None,
        quick_play_override: None,
        quick_play_singleplayer: Some("OldWorld"),
    })
    .expect("build legacy quickPlaySingleplayer cmd");
    assert!(!cmd_sp_legacy
        .args
        .contains(&"--quickPlaySingleplayer".to_string()));
}

#[test]
fn legacy_natives_flag_single_pass_substitution_and_ipv6_split_work() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let pool = SharedPool::from_data_root(tmp.path());

    // Regression A8① + A8③: legacy 1.12.2 manifest without `arguments`, player name containing
    // literal `${auth_access_token}`, and bare IPv6 `::1` quick-play server.
    let legacy_json = r#"{
        "id": "1.12.2",
        "mainClass": "net.minecraft.client.main.Main",
        "minecraftArguments": "--username ${auth_player_name} --accessToken ${auth_access_token}"
    }"#;
    let ver: VersionJson = serde_json::from_str(legacy_json).expect("parse 1.12.2");
    let inst = sample_instance("1.12.2", vec![], "::1");
    let mut tricky_auth = sample_auth();
    tricky_auth.username = "Player_${auth_access_token}".to_string();

    let cmd = build_launch_command(&LaunchBuildInput {
        instance: &inst,
        game_dir: tmp.path(),
        is_clone: false,
        java_path: PathBuf::from("/usr/bin/java"),
        pool: &pool,
        version: &ver,
        loader_patch: None,
        auth: &tricky_auth,
        host: HostPlatform::new(HostOs::Linux, TargetArch::X86_64),
        system_total_memory_mb: Some(8_192),
        global_memory_mb: None,
        quick_play_override: None,
        quick_play_singleplayer: None,
    })
    .expect("build 1.12.2 command");

    assert!(
        cmd.args
            .iter()
            .any(|a| a.starts_with("-Djava.library.path=")),
        "legacy 1.12.2 must inject -Djava.library.path"
    );
    let user_idx = cmd
        .args
        .iter()
        .position(|a| a == "--username")
        .expect("--username flag");
    assert_eq!(
        cmd.args[user_idx + 1],
        "Player_${auth_access_token}",
        "single-pass substitute_vars must never expand placeholders inside replacement values"
    );

    let srv_idx = cmd
        .args
        .iter()
        .position(|a| a == "--server")
        .expect("--server flag");
    assert_eq!(cmd.args[srv_idx + 1], "::1");
    let port_idx = cmd
        .args
        .iter()
        .position(|a| a == "--port")
        .expect("--port flag");
    assert_eq!(cmd.args[port_idx + 1], "25565");

    assert_eq!(command::split_host_port("[::1]:25570"), ("::1", 25570));
    assert_eq!(command::split_host_port("[::1]"), ("::1", 25565));
    assert_eq!(command::split_host_port("::1"), ("::1", 25565));
}
