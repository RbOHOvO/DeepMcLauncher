//! Mojang 版本清单规则求值与共享公共池 (`SharedPool`) 启动前快速完整性自检单测（共 3 项）。
//! Unit tests for Mojang manifest rule evaluation and shared pool integrity checks.

use sha1::{Digest as _, Sha1};

use super::*;
use crate::java::platform::{HostOs, HostPlatform};
use crate::types::TargetArch;

#[test]
fn evaluates_mojang_library_and_argument_rules() {
    let json = r#"{
        "id": "26.1",
        "mainClass": "net.minecraft.client.main.Main",
        "javaVersion": { "component": "java-runtime-epsilon", "majorVersion": 25 },
        "libraries": [
            {
                "name": "org.lwjgl:lwjgl:3.3.3",
                "downloads": {
                    "artifact": {
                        "path": "org/lwjgl/lwjgl/3.3.3/lwjgl-3.3.3.jar",
                        "sha1": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                        "size": 1024,
                        "url": "https://libraries.minecraft.net/org/lwjgl/lwjgl/3.3.3/lwjgl-3.3.3.jar"
                    }
                }
            },
            {
                "name": "org.lwjgl:lwjgl:3.3.3:natives-macos-arm64",
                "rules": [{ "action": "allow", "os": { "name": "osx", "arch": "arm64" } }]
            },
            {
                "name": "org.lwjgl:lwjgl:3.3.3:natives-windows",
                "rules": [{ "action": "allow", "os": { "name": "windows" } }]
            }
        ],
        "arguments": {
            "jvm": [
                { "rules": [{ "action": "allow", "os": { "name": "osx" } }], "value": "-XstartOnFirstThread" },
                "-cp",
                "${classpath}"
            ],
            "game": [
                "--username",
                "${auth_player_name}",
                { "rules": [{ "action": "allow", "features": { "has_custom_resolution": true } }], "value": ["--width", "${resolution_width}"] }
            ]
        }
    }"#;

    let version: VersionJson = serde_json::from_str(json).expect("parse version json");
    assert_eq!(version.required_java_major(), 25);
    assert_eq!(version.java_component(), Some("java-runtime-epsilon"));

    let mac_ctx = RuleContext::for_platform(HostPlatform::new(HostOs::MacOs, TargetArch::Arm64))
        .with_feature("has_custom_resolution", true);
    let mac_libs = version.active_libraries(&mac_ctx);
    assert_eq!(mac_libs.len(), 2);
    assert!(mac_libs.iter().any(|l| l.name.contains("macos-arm64")));
    assert!(!mac_libs.iter().any(|l| l.name.contains("windows")));

    let mac_jvm = version.resolved_jvm_args(&mac_ctx);
    assert!(mac_jvm.contains(&"-XstartOnFirstThread".to_string()));
    let mac_game = version.resolved_game_args(&mac_ctx);
    assert!(mac_game.contains(&"--width".to_string()));

    let win_ctx = RuleContext::for_platform(HostPlatform::new(HostOs::Windows, TargetArch::X86_64));
    let win_libs = version.active_libraries(&win_ctx);
    assert_eq!(win_libs.len(), 2);
    assert!(win_libs.iter().any(|l| l.name.contains("windows")));
    assert!(!version
        .resolved_jvm_args(&win_ctx)
        .contains(&"-XstartOnFirstThread".to_string()));
}

#[test]
fn parses_legacy_minecraft_arguments_and_maven_coords() {
    let json = r#"{
        "id": "1.12.2",
        "mainClass": "net.minecraft.client.main.Main",
        "minecraftArguments": "--username ${auth_player_name} --version ${version_name}"
    }"#;
    let version: VersionJson = serde_json::from_str(json).expect("parse legacy json");
    assert_eq!(version.required_java_major(), 8);
    let ctx = RuleContext::for_platform(HostPlatform::new(HostOs::Linux, TargetArch::X86_64));
    assert_eq!(
        version.resolved_game_args(&ctx),
        vec![
            "--username",
            "${auth_player_name}",
            "--version",
            "${version_name}"
        ]
    );

    let rel = maven_coord_to_rel_path("net.fabricmc:fabric-loader:0.16.10").expect("coord");
    assert_eq!(
        rel,
        "net/fabricmc/fabric-loader/0.16.10/fabric-loader-0.16.10.jar"
    );
    let classified =
        maven_coord_to_rel_path("org.lwjgl:lwjgl:3.3.3:natives-macos-arm64").expect("coord");
    assert_eq!(
        classified,
        "org/lwjgl/lwjgl/3.3.3/lwjgl-3.3.3-natives-macos-arm64.jar"
    );
}

#[test]
fn collects_missing_and_corrupted_libraries_in_rapid_prelaunch_check() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let pool = SharedPool::from_data_root(tmp.path());

    let good_bytes = b"valid-library-jar-content";
    let good_sha1 = hex::encode(Sha1::digest(good_bytes));
    let good_rel = "com/example/good/1.0/good-1.0.jar";
    let good_path = pool.library_path(good_rel).unwrap();
    std::fs::create_dir_all(good_path.parent().expect("parent")).expect("mkdir");
    std::fs::write(&good_path, good_bytes).expect("write good lib");

    let bad_rel = "com/example/corrupt/1.0/corrupt-1.0.jar";
    let bad_path = pool.library_path(bad_rel).unwrap();
    std::fs::create_dir_all(bad_path.parent().expect("parent")).expect("mkdir");
    std::fs::write(&bad_path, b"corrupted-bytes-of-same-len").expect("write corrupt lib");

    let version_json = format!(
        r#"{{
            "id": "1.21.1",
            "mainClass": "net.minecraft.client.main.Main",
            "downloads": {{
                "client": {{
                    "sha1": "1111111111111111111111111111111111111111",
                    "size": 100,
                    "url": "https://piston-data.mojang.com/client.jar"
                }}
            }},
            "libraries": [
                {{
                    "name": "com.example:good:1.0",
                    "downloads": {{
                        "artifact": {{
                            "path": "{good_rel}",
                            "sha1": "{good_sha1}",
                            "size": {},
                            "url": "https://libraries.minecraft.net/{good_rel}"
                        }}
                    }}
                }},
                {{
                    "name": "com.example:corrupt:1.0",
                    "downloads": {{
                        "artifact": {{
                            "path": "{bad_rel}",
                            "sha1": "2222222222222222222222222222222222222222",
                            "size": {},
                            "url": "https://libraries.minecraft.net/{bad_rel}"
                        }}
                    }}
                }},
                {{
                    "name": "com.example:missing:1.0",
                    "downloads": {{
                        "artifact": {{
                            "path": "com/example/missing/1.0/missing-1.0.jar",
                            "sha1": "3333333333333333333333333333333333333333",
                            "size": 50,
                            "url": "https://libraries.minecraft.net/com/example/missing/1.0/missing-1.0.jar"
                        }}
                    }}
                }}
            ]
        }}"#,
        good_bytes.len(),
        b"corrupted-bytes-of-same-len".len()
    );

    let version: VersionJson = serde_json::from_str(&version_json).expect("parse version");
    let rule_ctx = RuleContext::for_platform(HostPlatform::new(HostOs::MacOs, TargetArch::Arm64));

    // With verify_hashes = true: client.jar (missing), corrupt-1.0.jar (bad sha1), missing-1.0.jar (missing) -> 3 items.
    let missing = pool
        .collect_missing_files(&version, &[], None, &rule_ctx, true)
        .expect("collect missing");
    assert_eq!(missing.len(), 3);
    assert!(missing.iter().all(|item| item.dest_path != good_path));
    assert!(missing.iter().any(|item| item.dest_path == bad_path));
}

#[tokio::test]
async fn hardened_maven_coords_os_version_regex_native_only_and_parallel_pool_check() {
    // Regression A8③: reject traversal & separator characters in Maven coordinates.
    for bad_coord in [
        "../../etc:passwd:1.0",
        "com..evil:lib:1.0",
        "com.evil:..:1.0",
        "com.evil:lib:1.0/../../sh",
        "com.evil:lib:1.0:../pwn",
        "com.evil:lib:1.0@jar/../../x",
    ] {
        assert!(
            maven_coord_to_rel_path(bad_coord).is_err(),
            "expected unsafe coord `{bad_coord}` to fail"
        );
    }

    // Regression A8③ + B6: `os.version` regex evaluation (cached).
    let win10_ctx =
        RuleContext::for_platform(HostPlatform::new(HostOs::Windows, TargetArch::X86_64))
            .with_os_version(Some("10.0.22631".to_string()));
    let win_rule = ManifestRule {
        action: "allow".to_string(),
        os: Some(OsRuleSpec {
            name: Some("windows".to_string()),
            version: Some("^10\\.".to_string()),
            arch: None,
        }),
        features: Default::default(),
    };
    assert!(evaluate_rules(std::slice::from_ref(&win_rule), &win10_ctx));
    let win8_ctx = win10_ctx.clone().with_os_version(Some("6.3".to_string()));
    assert!(!evaluate_rules(&[win_rule], &win8_ctx));

    // Regression A8② + B5: native-only classifier library without main `artifact` + >=16 assets.
    let tmp = tempfile::tempdir().expect("tempdir");
    let pool = SharedPool::from_data_root(tmp.path());

    let mut objects = std::collections::BTreeMap::new();
    for idx in 0..20_u32 {
        let content = format!("asset-payload-{idx}");
        let sha1 = hex::encode(Sha1::digest(content.as_bytes()));
        let obj_path = pool.asset_object_path(&sha1).unwrap();
        if idx < 18 {
            std::fs::create_dir_all(obj_path.parent().unwrap()).unwrap();
            std::fs::write(&obj_path, content.as_bytes()).unwrap();
        }
        objects.insert(
            format!("sound_{idx}.ogg"),
            AssetObject {
                hash: sha1,
                size: content.len() as u64,
            },
        );
    }
    let asset_index = AssetIndexJson { objects };

    let version_json = r#"{
        "id": "1.12.2",
        "mainClass": "net.minecraft.client.main.Main",
        "libraries": [
            {
                "name": "org.lwjgl.lwjgl:lwjgl-platform:2.9.4-nightly",
                "natives": { "windows": "natives-windows" },
                "downloads": {
                    "classifiers": {
                        "natives-windows": {
                            "sha1": "4444444444444444444444444444444444444444",
                            "size": 256,
                            "url": "https://libraries.minecraft.net/org/lwjgl/lwjgl/lwjgl-platform/2.9.4-nightly/lwjgl-platform-2.9.4-nightly-natives-windows.jar"
                        }
                    }
                }
            }
        ]
    }"#;
    let version: VersionJson = serde_json::from_str(version_json).expect("parse 1.12.2 json");

    let missing = pool
        .collect_missing_files_async(version, vec![], Some(asset_index), win10_ctx, true)
        .await
        .expect("async parallel pool check");
    // Exactly 1 native classifier JAR + 2 missing assets (NO phantom main `lwjgl-platform-2.9.4-nightly.jar`!).
    assert_eq!(missing.len(), 3);
    assert!(missing.iter().any(|i| i
        .dest_path
        .to_string_lossy()
        .ends_with("lwjgl-platform-2.9.4-nightly-natives-windows.jar")));
    assert!(!missing.iter().any(|i| i
        .dest_path
        .to_string_lossy()
        .ends_with("lwjgl-platform-2.9.4-nightly.jar")));
}

#[test]
fn checked_pool_paths_reject_windows_and_relative_escape_and_normalize_hashes() {
    let root = tempfile::tempdir().unwrap();
    let pool = SharedPool::from_data_root(root.path());
    for raw in [
        "",
        "/abs.jar",
        "x//y.jar",
        "x/./y.jar",
        "x/../y.jar",
        "x/y.jar/",
        "x/AUX.jar",
        "x/COM9.bin",
        "x/COM¹.txt",
        r"C:\file.jar",
        r"\\server\share",
        "x/alt:stream",
        "x/x\n.jar",
    ] {
        assert_eq!(
            pool.library_path(raw).unwrap_err().code,
            crate::ErrorCode::InvalidParams,
            "{raw}"
        );
    }
    for raw in ["", ".", "..", "../outside", r"dir\file", "NUL", "CON.file"] {
        assert!(pool.asset_index_path(raw).is_err());
        assert!(pool.version_json_path(raw).is_err());
        assert!(pool.client_jar_path(raw).is_err());
    }
    for raw in ["../../escape", "éééééééééééééééééééé", &"G".repeat(40)] {
        assert!(pool.asset_object_path(raw).is_err());
    }
    let hash = "Ab".repeat(20);
    assert_eq!(
        pool.asset_object_path(&hash).unwrap(),
        pool.assets_dir()
            .join("objects")
            .join("ab")
            .join(hash.to_lowercase())
    );
}

#[cfg(unix)]
#[test]
fn checked_pool_paths_reject_directory_and_file_symlinks() {
    use std::os::unix::fs::symlink;

    let root = tempfile::tempdir().unwrap();
    let pool = SharedPool::from_data_root(root.path());
    let outside = root.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    symlink(&outside, pool.pool_root()).unwrap();
    assert_eq!(
        pool.asset_index_path("1").unwrap_err().code,
        crate::ErrorCode::SandboxViolation
    );
    std::fs::remove_file(pool.pool_root()).unwrap();
    std::fs::create_dir(pool.pool_root()).unwrap();
    symlink(&outside, pool.libraries_dir()).unwrap();
    assert_eq!(
        pool.library_path("a.jar").unwrap_err().code,
        crate::ErrorCode::SandboxViolation
    );
    let manifest = pool.version_json_path("1.21.1").unwrap();
    std::fs::create_dir_all(manifest.parent().unwrap()).unwrap();
    symlink(outside.join("absent"), manifest).unwrap();
    assert_eq!(
        pool.version_json_path("1.21.1").unwrap_err().code,
        crate::ErrorCode::SandboxViolation
    );
}

#[cfg(unix)]
#[test]
fn pool_fast_path_rejects_link_replaced_after_target_resolution() {
    use std::os::unix::fs::symlink;

    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("library.jar");
    let outside = dir.path().join("outside.jar");
    std::fs::write(&file, b"jar").unwrap();
    std::fs::write(&outside, b"jar").unwrap();
    assert!(super::pool::verify_file_integrity(
        &file,
        Some(3),
        None,
        false
    ));
    std::fs::remove_file(&file).unwrap();
    symlink(&outside, &file).unwrap();
    let sha = super::pool::compute_file_sha1(&outside).unwrap();
    assert!(!super::pool::verify_file_integrity(
        &file,
        Some(3),
        None,
        false
    ));
    assert!(!super::pool::verify_file_integrity(
        &file,
        Some(3),
        Some(&sha),
        true
    ));
}

#[cfg(unix)]
#[test]
fn pool_fast_path_rejects_replaced_intermediate_library_directory() {
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::path::Path;

    use super::pool::{compute_file_sha1, verify_file_integrity, verify_pool_file};
    use crate::storage::dir_handle::BoundDir;

    let temp = tempfile::tempdir().unwrap();
    let pool = super::SharedPool::from_data_root(temp.path());
    let relative = Path::new("libraries/org/example/library.jar");
    let dest = pool.library_path("org/example/library.jar").unwrap();
    fs::create_dir_all(dest.parent().unwrap()).unwrap();
    fs::write(&dest, b"jar").unwrap();
    let digest = compute_file_sha1(&dest).unwrap();
    let root = BoundDir::open(pool.pool_root()).unwrap();
    assert!(verify_pool_file(
        &root,
        relative,
        Some(3),
        Some(&digest),
        true
    ));

    let ancestor = pool.libraries_dir().join("org");
    let moved = temp.path().join("outside");
    fs::rename(&ancestor, &moved).unwrap();
    symlink(&moved, ancestor).unwrap();
    assert!(!verify_pool_file(&root, relative, Some(3), None, false));
    assert!(!verify_pool_file(
        &root,
        relative,
        Some(3),
        Some(&digest),
        true
    ));
    assert!(!verify_file_integrity(&dest, Some(3), Some(&digest), true));
    assert!(!pool.verify_file(&dest, Some(3), Some(&digest), true));

    // Red-team `#140`: Maven coordinate containing a `"pool"` segment (`org_link/pool/1.0/a.jar`)
    // beneath an intermediate symlink `org_link -> outside` MUST return `false` for both `pool.verify_file` and `verify_file_integrity`!
    let outside_nested_pool = moved.join("pool/1.0");
    fs::create_dir_all(&outside_nested_pool).unwrap();
    fs::write(outside_nested_pool.join("a.jar"), b"jar").unwrap();
    let tricky_dest = pool.library_path("org_link/pool/1.0/a.jar").unwrap();
    symlink(&moved, pool.libraries_dir().join("org_link")).unwrap();
    assert_eq!(
        pool.library_path("org_link/pool/1.0/a.jar")
            .unwrap_err()
            .code,
        crate::ErrorCode::SandboxViolation
    );
    assert!(!pool.verify_file(&tricky_dest, Some(3), Some(&digest), true));
    assert!(!verify_file_integrity(
        &tricky_dest,
        Some(3),
        Some(&digest),
        true
    ));

    // Also verify `#137-2` compatibility: when `<DataRoot>` itself sits behind a symlinked mount,
    // `mounted_pool.verify_file` accepts genuine pool files and still rejects `org_link/pool/1.0/a.jar`.
    let real_jar = pool.library_path("com/valid/pool/1.0/ok.jar").unwrap();
    fs::create_dir_all(real_jar.parent().unwrap()).unwrap();
    fs::write(&real_jar, b"jar").unwrap();
    let mount_holder = tempfile::tempdir().unwrap();
    let mounted_data_root = mount_holder.path().join("mounted_data");
    symlink(temp.path(), &mounted_data_root).unwrap();
    let mounted_pool = super::SharedPool::from_data_root(&mounted_data_root);
    let mounted_ok = mounted_pool
        .library_path("com/valid/pool/1.0/ok.jar")
        .unwrap();
    assert!(mounted_pool.verify_file(&mounted_ok, Some(3), Some(&digest), true));
    let mounted_tricky = mounted_pool.libraries_dir().join("org_link/pool/1.0/a.jar");
    assert!(!mounted_pool.verify_file(&mounted_tricky, Some(3), Some(&digest), true));
}

#[test]
fn large_fast_pool_scan_matches_sequential_order_and_rejects_symlinks() {
    let tmp = tempfile::tempdir().unwrap();
    let pool = SharedPool::from_data_root(tmp.path());
    let version: VersionJson =
        serde_json::from_str(r#"{"id":"1.21.1","mainClass":"Main"}"#).unwrap();
    let ctx = RuleContext::for_platform(HostPlatform::current());
    let mut index = AssetIndexJson {
        objects: Default::default(),
    };
    let mut sequential = Vec::new();
    for group in 0..4 {
        let mut small = AssetIndexJson {
            objects: Default::default(),
        };
        for i in group * 20..(group + 1) * 20 {
            let hash = format!("{i:040x}");
            if i % 3 != 0 {
                let path = pool.asset_object_path(&hash).unwrap();
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, b"x").unwrap();
            }
            small
                .objects
                .insert(format!("asset-{i:02}"), AssetObject { hash, size: 1 });
        }
        sequential.extend(
            pool.collect_missing_files(&version, &[], Some(&small), &ctx, false)
                .unwrap(),
        );
        index.objects.extend(small.objects);
    }
    // An alias of asset-15 must reuse its lowercase digest and retain its first size.
    index.objects.insert(
        "duplicate".into(),
        AssetObject {
            hash: format!("{:040X}", 15),
            size: 2,
        },
    );
    let scanned = pool
        .collect_missing_files(&version, &[], Some(&index), &ctx, false)
        .unwrap();
    assert_eq!(scanned, sequential);
    assert_eq!(scanned.len(), 27);
    #[cfg(unix)]
    {
        let missing = &scanned[0].dest_path;
        let outside = tmp.path().join("outside");
        std::fs::write(&outside, b"x").unwrap();
        std::os::unix::fs::symlink(outside, missing).unwrap();
        let error = pool
            .collect_missing_files(&version, &[], Some(&index), &ctx, false)
            .unwrap_err();
        assert_eq!(error.code, crate::ErrorCode::SandboxViolation);
    }
}
