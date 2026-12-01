//! 外部 `.minecraft` 目录扫描（PCL2 / HMCL / 官方启动器）与内容安全迁移单元测试。

use serde_json::{json, Value};

use super::*;
use crate::events::TOPIC_TASK_PROGRESS_BATCH;

fn write_json(path: &Path, val: &Value) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, serde_json::to_vec_pretty(val).unwrap()).unwrap();
}

#[test]
fn scans_vanilla_fabric_neoforge_forge_quilt_and_single_version_dirs() {
    let tmp = tempfile::tempdir().unwrap();
    let mc = tmp.path().join(".minecraft");

    // 1. Shared .minecraft root content (used by non-isolated versions)
    fs::create_dir_all(mc.join("mods")).unwrap();
    fs::write(mc.join("mods/shared_a.jar"), b"jar").unwrap();
    fs::write(mc.join("mods/shared_b.jar.disabled"), b"jar").unwrap();
    fs::create_dir_all(mc.join("saves/SharedWorld")).unwrap();
    fs::create_dir_all(mc.join("resourcepacks")).unwrap();

    // Vanilla (non-isolated)
    write_json(
        &mc.join("versions/1.21.1/1.21.1.json"),
        &json!({ "id": "1.21.1", "type": "release" }),
    );

    // Fabric (isolated with own mods + config + shaderpacks)
    let fab_dir = mc.join("versions/Fabric-1.21.1");
    write_json(
        &fab_dir.join("Fabric-1.21.1.json"),
        &json!({
            "id": "fabric-loader-0.16.10-1.21.1",
            "inheritsFrom": "1.21.1",
            "libraries": [
                { "name": "net.fabricmc:fabric-loader:0.16.10" }
            ]
        }),
    );
    fs::create_dir_all(fab_dir.join("mods")).unwrap();
    fs::write(fab_dir.join("mods/sodium.jar"), b"sodium").unwrap();
    fs::create_dir_all(fab_dir.join("config")).unwrap();
    fs::create_dir_all(fab_dir.join("shaderpacks")).unwrap();

    // NeoForge via HMCL/PCL2 `patches` (non-isolated)
    write_json(
        &mc.join("versions/PCL-Neo/PCL-Neo.json"),
        &json!({
            "id": "PCL-Neo",
            "patches": [
                { "id": "game", "version": "1.21.1" },
                { "id": "neoforge", "version": "21.1.72" }
            ]
        }),
    );

    // Forge via arguments.game `--fml.forgeVersion`
    write_json(
        &mc.join("versions/Forge-1.20.1/Forge-1.20.1.json"),
        &json!({
            "id": "1.20.1-forge-47.3.0",
            "inheritsFrom": "1.20.1",
            "arguments": {
                "game": ["--fml.forgeVersion", "47.3.0", "--fml.mcVersion", "1.20.1"]
            }
        }),
    );

    // Quilt via libraries
    write_json(
        &mc.join("versions/Quilt-1.20.1/Quilt-1.20.1.json"),
        &json!({
            "id": "quilt-loader-0.26.4-1.20.1",
            "inheritsFrom": "1.20.1",
            "libraries": [
                { "name": "org.quiltmc:quilt-loader:0.26.4" }
            ]
        }),
    );

    let versions = scan_external_minecraft_dir(&mc).unwrap();
    assert_eq!(versions.len(), 5);

    let van = versions.iter().find(|v| v.version_id == "1.21.1").unwrap();
    assert_eq!(van.mc_version, "1.21.1");
    assert_eq!(van.loader, LoaderKind::Vanilla);
    assert!(!van.isolated);
    assert_eq!(van.mods_count, 2);
    assert_eq!(van.saves_count, 1);
    assert!(van.has_resourcepacks);

    let fab = versions
        .iter()
        .find(|v| v.version_id == "Fabric-1.21.1")
        .unwrap();
    assert_eq!(fab.mc_version, "1.21.1");
    assert_eq!(fab.loader, LoaderKind::Fabric);
    assert_eq!(fab.loader_version, "0.16.10");
    assert!(fab.isolated);
    assert_eq!(fab.mods_count, 1);
    assert_eq!(fab.saves_count, 0);
    assert!(fab.has_config);
    assert!(fab.has_shaderpacks);

    let neo = versions.iter().find(|v| v.version_id == "PCL-Neo").unwrap();
    assert_eq!(neo.mc_version, "1.21.1");
    assert_eq!(neo.loader, LoaderKind::NeoForge);
    assert_eq!(neo.loader_version, "21.1.72");

    let forge = versions
        .iter()
        .find(|v| v.version_id == "Forge-1.20.1")
        .unwrap();
    assert_eq!(forge.mc_version, "1.20.1");
    assert_eq!(forge.loader, LoaderKind::Forge);
    assert_eq!(forge.loader_version, "47.3.0");

    let quilt = versions
        .iter()
        .find(|v| v.version_id == "Quilt-1.20.1")
        .unwrap();
    assert_eq!(quilt.mc_version, "1.20.1");
    assert_eq!(quilt.loader, LoaderKind::Quilt);
    assert_eq!(quilt.loader_version, "0.26.4");

    // Direct single version dir scan
    let single = scan_external_minecraft_dir(&fab_dir).unwrap();
    assert_eq!(single.len(), 1);
    assert_eq!(single[0].version_id, "Fabric-1.21.1");
    assert_eq!(single[0].loader, LoaderKind::Fabric);
}

#[test]
fn copies_safe_contents_skips_junk_and_links_and_emits_progress() {
    let tmp = tempfile::tempdir().unwrap();
    let mc = tmp.path().join(".minecraft");
    let ver_dir = mc.join("versions/PackA");
    write_json(
        &ver_dir.join("PackA.json"),
        &json!({ "id": "PackA", "inheritsFrom": "1.21.1", "libraries": [{"name": "net.fabricmc:fabric-loader:0.16.10"}] }),
    );
    fs::create_dir_all(ver_dir.join("mods")).unwrap();
    fs::write(ver_dir.join("mods/a.jar"), b"mod-bytes").unwrap();
    fs::write(ver_dir.join("mods/.DS_Store"), b"junk").unwrap();
    fs::create_dir_all(ver_dir.join("config/sub")).unwrap();
    fs::write(ver_dir.join("config/sub/cfg.toml"), b"k = 1").unwrap();
    fs::create_dir_all(ver_dir.join("saves/World1")).unwrap();
    fs::write(ver_dir.join("saves/World1/level.dat"), b"world").unwrap();
    fs::create_dir_all(ver_dir.join("logs")).unwrap();
    fs::write(ver_dir.join("logs/latest.log"), b"log").unwrap();
    fs::create_dir_all(ver_dir.join("crash-reports")).unwrap();
    fs::write(ver_dir.join("crash-reports/crash.txt"), b"crash").unwrap();
    fs::create_dir_all(ver_dir.join(".dmc")).unwrap();
    fs::write(ver_dir.join(".dmc/secret.json"), b"skip").unwrap();
    fs::write(ver_dir.join("options.txt"), b"fov:1.0\n").unwrap();

    #[cfg(unix)]
    {
        let outside = tmp.path().join("outside.jar");
        fs::write(&outside, b"escape").unwrap();
        std::os::unix::fs::symlink(&outside, ver_dir.join("mods/link.jar")).unwrap();
    }

    let bus = EventBus::default();
    let mut rx = bus.subscribe();
    let target = tmp.path().join("target_inst");
    fs::create_dir_all(&target).unwrap();

    // Without saves
    let copied = copy_external_version_contents(
        &mc,
        "PackA",
        &target,
        false,
        Some(&bus),
        &CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(copied, 3); // mods/a.jar, config/sub/cfg.toml, options.txt
    assert!(target.join("mods/a.jar").is_file());
    assert!(target.join("config/sub/cfg.toml").is_file());
    assert!(target.join("options.txt").is_file());
    assert!(!target.join("mods/.DS_Store").exists());
    assert!(!target.join("mods/link.jar").exists());
    assert!(!target.join("saves/World1/level.dat").exists());
    assert!(!target.join("logs/latest.log").exists());
    assert!(!target.join("crash-reports/crash.txt").exists());
    assert!(!target.join(".dmc/secret.json").exists());

    let mut saw_completed = false;
    while let Ok(env) = rx.try_recv() {
        assert_eq!(env.topic, TOPIC_TASK_PROGRESS_BATCH);
        assert_eq!(
            env.payload["tasks"][0]["label"],
            "instance.import_external_mc"
        );
        if env.payload["tasks"][0]["status"] == "completed" {
            saw_completed = true;
        }
    }
    assert!(saw_completed);

    // With saves enabled
    let target2 = tmp.path().join("target_inst_saves");
    fs::create_dir_all(&target2).unwrap();
    let copied2 = copy_external_version_contents(
        &mc,
        "PackA",
        &target2,
        true,
        None,
        &CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(copied2, 4);
    assert!(target2.join("saves/World1/level.dat").is_file());
}

#[test]
fn external_import_rejects_oversized_world_file_and_unreadable_subdir_instead_of_silent_drop() {
    let tmp = tempfile::tempdir().unwrap();
    let mc = tmp.path().join(".minecraft");
    let ver_dir = mc.join("versions/BigWorld");
    write_json(
        &ver_dir.join("BigWorld.json"),
        &json!({ "id": "BigWorld", "type": "release" }),
    );
    fs::create_dir_all(ver_dir.join("saves/HugeWorld/region")).unwrap();
    fs::write(ver_dir.join("saves/HugeWorld/level.dat"), b"meta").unwrap();
    let huge = ver_dir.join("saves/HugeWorld/region/r.0.0.mca");
    let f = File::create(&huge).unwrap();
    f.set_len(MAX_SINGLE_FILE_BYTES + 1).unwrap();
    drop(f);

    let target = tmp.path().join("target_big");
    fs::create_dir_all(&target).unwrap();
    let err = copy_external_version_contents_with_call_id(
        &mc,
        "BigWorld",
        &target,
        true,
        Some("call_import_42"),
        None,
        &CancellationToken::new(),
    )
    .unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidParams);
    assert!(
        err.message.contains("r.0.0.mca"),
        "error must report relative path: {}",
        err.message
    );
    assert!(!target.join("saves/HugeWorld/level.dat").exists());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::remove_file(&huge).unwrap();
        let locked_dir = ver_dir.join("saves/HugeWorld/locked_dim");
        fs::create_dir_all(&locked_dir).unwrap();
        fs::write(locked_dir.join("data.dat"), b"important").unwrap();
        fs::set_permissions(&locked_dir, fs::Permissions::from_mode(0o000)).unwrap();
        let os_enforces_chmod = fs::read_dir(&locked_dir).is_err();
        let perm_res = copy_external_version_contents(
            &mc,
            "BigWorld",
            &target,
            true,
            None,
            &CancellationToken::new(),
        );
        fs::set_permissions(&locked_dir, fs::Permissions::from_mode(0o700)).unwrap();
        if os_enforces_chmod {
            let perm_err = perm_res.unwrap_err();
            assert!(
                perm_err.message.contains("locked_dim")
                    || perm_err.code == ErrorCode::SandboxViolation,
                "unexpected error: {perm_err:?}"
            );
        }
    }
}
