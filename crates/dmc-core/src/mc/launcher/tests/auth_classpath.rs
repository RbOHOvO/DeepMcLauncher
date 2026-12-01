//! Authentication argument substitution and macOS JNA classpath selection.

use super::*;

#[test]
fn launch_command_substitutes_auth_xuid_and_client_id_with_zero_fallback() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let pool = SharedPool::from_data_root(tmp.path());
    let inst = sample_instance("1.21.4", vec![], "");
    let ver: VersionJson = serde_json::from_str(
        r#"{
            "id": "1.21.4",
            "mainClass": "net.minecraft.client.main.Main",
            "assets": "19",
            "arguments": {
                "jvm": ["-cp", "${classpath}"],
                "game": [
                    "--username", "${auth_player_name}",
                    "--accessToken", "${auth_access_token}",
                    "--xuid", "${auth_xuid}",
                    "--clientId", "${clientid}"
                ]
            }
        }"#,
    )
    .expect("parse version with xuid and clientId");

    let mut auth = sample_auth();
    auth.xuid = Some("2533274839000001".to_string());
    auth.client_id = Some("mock-ms-client-id".to_string());
    let cmd = build_launch_command(&LaunchBuildInput {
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
    .expect("build launch cmd with xuid and client_id");
    let xuid_idx = cmd.args.iter().position(|a| a == "--xuid").expect("--xuid");
    assert_eq!(cmd.args[xuid_idx + 1], "2533274839000001");
    let cid_idx = cmd
        .args
        .iter()
        .position(|a| a == "--clientId")
        .expect("--clientId");
    assert_eq!(cmd.args[cid_idx + 1], "mock-ms-client-id");

    let fallback_auth = sample_auth();
    let fallback_cmd = build_launch_command(&LaunchBuildInput {
        instance: &inst,
        game_dir: tmp.path(),
        is_clone: false,
        java_path: PathBuf::from("/usr/bin/java"),
        pool: &pool,
        version: &ver,
        loader_patch: None,
        auth: &fallback_auth,
        host: HostPlatform::new(HostOs::Linux, TargetArch::X86_64),
        system_total_memory_mb: Some(16_384),
        global_memory_mb: None,
        quick_play_override: None,
        quick_play_singleplayer: None,
    })
    .expect("build launch cmd with fallback zero");
    let xuid_idx = fallback_cmd
        .args
        .iter()
        .position(|a| a == "--xuid")
        .expect("--xuid");
    assert_eq!(fallback_cmd.args[xuid_idx + 1], "0");
    let cid_idx = fallback_cmd
        .args
        .iter()
        .position(|a| a == "--clientId")
        .expect("--clientId");
    assert_eq!(fallback_cmd.args[cid_idx + 1], "0");
}

#[test]
fn macos_jna_patch_matches_legacy_5x_and_substitutes_classpath_only_on_macos() {
    use crate::mc::macos_jna::{
        macos_jna_override_download_items, patch_for_macos_jna_coord, JNA_5_14_0,
        JNA_PLATFORM_5_14_0,
    };
    use crate::mc::manifest::RuleContext;

    assert_eq!(
        patch_for_macos_jna_coord("net.java.dev.jna:jna:5.12.1"),
        Some(JNA_5_14_0)
    );
    assert_eq!(
        patch_for_macos_jna_coord("net.java.dev.jna:jna:5.8.0"),
        Some(JNA_5_14_0)
    );
    assert_eq!(
        patch_for_macos_jna_coord("net.java.dev.jna:jna-platform:5.12.1"),
        Some(JNA_PLATFORM_5_14_0)
    );
    assert_eq!(
        patch_for_macos_jna_coord("net.java.dev.jna:jna:5.14.0"),
        None
    );
    assert_eq!(
        patch_for_macos_jna_coord("net.java.dev.jna:jna:5.13.0"),
        None
    );
    assert_eq!(
        patch_for_macos_jna_coord("net.java.dev.jna:jna:4.4.0"),
        None
    );

    let tmp = tempfile::tempdir().expect("tempdir");
    let pool = SharedPool::from_data_root(tmp.path());
    let ver: VersionJson = serde_json::from_str(
        r#"{
            "id": "1.20.1",
            "mainClass": "net.minecraft.client.main.Main",
            "assets": "5",
            "libraries": [
                {
                    "name": "net.java.dev.jna:jna:5.12.1",
                    "downloads": { "artifact": { "path": "net/java/dev/jna/jna/5.12.1/jna-5.12.1.jar", "sha1": "0000000000000000000000000000000000000000", "size": 10, "url": "https://libraries.minecraft.net/net/java/dev/jna/jna/5.12.1/jna-5.12.1.jar" } }
                },
                {
                    "name": "net.java.dev.jna:jna-platform:5.12.1",
                    "downloads": { "artifact": { "path": "net/java/dev/jna/jna-platform/5.12.1/jna-platform-5.12.1.jar", "sha1": "0000000000000000000000000000000000000000", "size": 10, "url": "https://libraries.minecraft.net/net/java/dev/jna/jna-platform/5.12.1/jna-platform-5.12.1.jar" } }
                }
            ],
            "arguments": {
                "jvm": ["-cp", "${classpath}"],
                "game": ["--username", "${auth_player_name}"]
            }
        }"#,
    )
    .expect("parse 1.20.1 version");

    let mac_ctx = RuleContext::for_platform(HostPlatform::new(HostOs::MacOs, TargetArch::Arm64));
    let linux_ctx = RuleContext::for_platform(HostPlatform::new(HostOs::Linux, TargetArch::X86_64));
    assert_eq!(
        macos_jna_override_download_items(&ver, &pool, &mac_ctx)
            .unwrap()
            .len(),
        2
    );
    assert!(macos_jna_override_download_items(&ver, &pool, &linux_ctx)
        .unwrap()
        .is_empty());

    // Place synthetic 5.14.0 jars in pool and verify macOS substitutes while Linux keeps 5.12.1.
    for rel in [JNA_5_14_0.rel_path, JNA_PLATFORM_5_14_0.rel_path] {
        let dest = pool.library_path(rel).unwrap();
        std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
        std::fs::write(&dest, b"mock-jna-5.14.0").unwrap();
    }
    let inst = sample_instance("1.20.1", vec![], "");
    let auth = sample_auth();
    let mac_cmd = build_launch_command(&LaunchBuildInput {
        instance: &inst,
        game_dir: tmp.path(),
        is_clone: false,
        java_path: PathBuf::from("/usr/bin/java"),
        pool: &pool,
        version: &ver,
        loader_patch: None,
        auth: &auth,
        host: HostPlatform::new(HostOs::MacOs, TargetArch::Arm64),
        system_total_memory_mb: Some(16_384),
        global_memory_mb: None,
        quick_play_override: None,
        quick_play_singleplayer: None,
    })
    .unwrap();
    let cp_idx = mac_cmd.args.iter().position(|a| a == "-cp").unwrap();
    let mac_cp = &mac_cmd.args[cp_idx + 1];
    assert!(mac_cp.contains("jna-5.14.0.jar"), "macOS cp: {mac_cp}");
    assert!(
        mac_cp.contains("jna-platform-5.14.0.jar"),
        "macOS cp: {mac_cp}"
    );
    assert!(!mac_cp.contains("jna-5.12.1.jar"), "macOS cp: {mac_cp}");

    let linux_cmd = build_launch_command(&LaunchBuildInput {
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
    .unwrap();
    let linux_cp_idx = linux_cmd.args.iter().position(|a| a == "-cp").unwrap();
    let linux_cp = &linux_cmd.args[linux_cp_idx + 1];
    assert!(linux_cp.contains("jna-5.12.1.jar"), "linux cp: {linux_cp}");
    assert!(!linux_cp.contains("jna-5.14.0.jar"), "linux cp: {linux_cp}");
}
