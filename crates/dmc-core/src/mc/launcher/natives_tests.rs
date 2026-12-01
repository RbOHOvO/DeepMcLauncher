//! 原生动态库 `BoundDir` 逐级绑定、防软链越界与 per-run 隔离目录单元测试。

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Write;

use tempfile::tempdir;
use zip::write::SimpleFileOptions;
use zip::ZipWriter;

use super::*;
use crate::java::platform::{HostOs, HostPlatform};
use crate::mc::launcher::{build_launch_command_with_natives_dir, LaunchBuildInput};
use crate::mc::manifest::{ArtifactDownload, LibraryDownloads, VersionLibrary};
use crate::types::{GameSpec, InstanceConfig, LaunchAuthTokens, LoaderKind};

fn make_version_with_native(pool: &SharedPool, host: HostPlatform) -> VersionJson {
    let classifier = match host.os {
        HostOs::MacOs => "natives-macos",
        HostOs::Linux => "natives-linux",
        HostOs::Windows => "natives-windows",
    };
    let ext = match host.os {
        HostOs::MacOs => "dylib",
        HostOs::Linux => "so",
        HostOs::Windows => "dll",
    };
    let rel = format!("org/lwjgl/lwjgl/3.3.3/lwjgl-3.3.3-{classifier}.jar");
    let jar_path = pool.library_path(&rel).unwrap();
    fs::create_dir_all(jar_path.parent().unwrap()).unwrap();
    let mut zip = ZipWriter::new(File::create(&jar_path).unwrap());
    zip.start_file(format!("liblwjgl_test.{ext}"), SimpleFileOptions::default())
        .unwrap();
    zip.write_all(b"native-binary-payload").unwrap();
    zip.finish().unwrap();
    let actual_size = fs::metadata(&jar_path).unwrap().len();
    let actual_sha1 = crate::mc::pool::compute_file_sha1(&jar_path).unwrap();

    let mut classifiers = BTreeMap::new();
    classifiers.insert(
        classifier.to_owned(),
        ArtifactDownload {
            path: Some(rel),
            sha1: actual_sha1,
            size: actual_size,
            url: "https://libraries.minecraft.net/test.jar".into(),
        },
    );
    let mut natives = BTreeMap::new();
    let os_key = match host.os {
        HostOs::MacOs => "osx",
        HostOs::Linux => "linux",
        HostOs::Windows => "windows",
    };
    natives.insert(os_key.to_owned(), classifier.to_owned());

    VersionJson {
        id: "1.12.2".into(),
        inherits_from: None,
        main_class: "net.minecraft.client.main.Main".into(),
        assets: Some("1.12".into()),
        asset_index: None,
        downloads: None,
        java_version: None,
        libraries: vec![VersionLibrary {
            name: "org.lwjgl:lwjgl:3.3.3".into(),
            downloads: Some(LibraryDownloads {
                artifact: None,
                classifiers,
            }),
            url: None,
            rules: Vec::new(),
            natives,
        }],
        arguments: None,
        minecraft_arguments: Some("--username ${auth_player_name}".into()),
        version_type: Some("release".into()),
    }
}

#[test]
fn prepare_natives_supports_per_run_isolation_and_cleanup() {
    let dir = tempdir().unwrap();
    let pool = SharedPool::from_data_root(dir.path());
    let game_dir = dir.path().join("instances/inst_1");
    fs::create_dir_all(&game_dir).unwrap();
    let host = HostPlatform::current();
    let version = make_version_with_native(&pool, host);

    let default_dir = prepare_natives_for_game_dir(&version, &pool, host, &game_dir, None).unwrap();
    assert!(default_dir.ends_with(".dmc/natives"));
    assert_eq!(fs::read_dir(&default_dir).unwrap().count(), 1);

    let isolated =
        prepare_natives_for_game_dir(&version, &pool, host, &game_dir, Some("run_isolated_01"))
            .unwrap();
    assert!(isolated.ends_with(".dmc/natives-runs/run_isolated_01"));
    assert_eq!(fs::read_dir(&isolated).unwrap().count(), 1);

    let cfg = InstanceConfig::new(
        "inst_1",
        "Test",
        "2026-11-28T00:00:00Z",
        GameSpec {
            mc_version: "1.12.2".into(),
            loader: LoaderKind::Vanilla,
            loader_version: String::new(),
        },
    );
    let auth = LaunchAuthTokens {
        username: "Player".into(),
        uuid: "00000000000000000000000000000000".into(),
        access_token: "0".into(),
        user_type: "legacy".into(),
        xuid: None,
        client_id: None,
        extra_jvm_args: Vec::new(),
    };
    let spec = build_launch_command_with_natives_dir(
        &LaunchBuildInput {
            instance: &cfg,
            game_dir: &game_dir,
            is_clone: false,
            java_path: dir.path().join("java"),
            pool: &pool,
            version: &version,
            loader_patch: None,
            auth: &auth,
            host,
            system_total_memory_mb: Some(8192),
            global_memory_mb: None,
            quick_play_override: None,
            quick_play_singleplayer: None,
        },
        Some(&isolated),
    )
    .unwrap();
    let expected_arg = format!("-Djava.library.path={}", isolated.display());
    assert!(spec.args.contains(&expected_arg));

    cleanup_isolated_natives_dir(&game_dir, "run_isolated_01");
    assert!(!isolated.exists());
    assert!(default_dir.exists());
}

#[cfg(unix)]
#[test]
fn prepare_natives_rejects_symlinked_dir_or_target_file_without_writing_outside() {
    use std::os::unix::fs::symlink;

    let dir = tempdir().unwrap();
    let outside = tempdir().unwrap();
    let pool = SharedPool::from_data_root(dir.path());
    let host = HostPlatform::current();
    let version = make_version_with_native(&pool, host);

    // Case 1: `.dmc/natives` is a symlink pointing outside `game_dir`.
    let game1 = dir.path().join("instances/inst_sym_dir");
    fs::create_dir_all(game1.join(".dmc")).unwrap();
    symlink(outside.path(), game1.join(".dmc/natives")).unwrap();
    let err = prepare_natives_for_game_dir(&version, &pool, host, &game1, None).unwrap_err();
    assert_eq!(err.code, crate::ErrorCode::SandboxViolation);
    assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);

    // Case 2: Target native binary inside real `.dmc/natives` is a symlink to outside victim file.
    let victim = outside.path().join("victim.bin");
    fs::write(&victim, b"original-outside-data").unwrap();
    let game2 = dir.path().join("instances/inst_sym_file");
    let natives2 = game2.join(".dmc/natives");
    fs::create_dir_all(&natives2).unwrap();
    let ext = match host.os {
        HostOs::MacOs => "dylib",
        HostOs::Linux => "so",
        HostOs::Windows => "dll",
    };
    symlink(&victim, natives2.join(format!("liblwjgl_test.{ext}"))).unwrap();
    let err2 = prepare_natives_for_game_dir(&version, &pool, host, &game2, None).unwrap_err();
    assert_eq!(err2.code, crate::ErrorCode::SandboxViolation);
    assert_eq!(fs::read(&victim).unwrap(), b"original-outside-data");
}

#[cfg(unix)]
#[test]
fn prepare_natives_allows_symlinked_mount_ancestor_but_rejects_symlinked_game_dir() {
    use crate::mc::manifest::RuleContext;
    use crate::storage::dir_handle::BoundDir;
    use std::os::unix::fs::symlink;

    // Cross-platform unit verification for Windows `\\?\` verbatim stripping (`#137-1`).
    use crate::storage::dir_handle::strip_safe_windows_verbatim;
    assert_eq!(
        strip_safe_windows_verbatim(r"\\?\C:\Users\Player\.dmc\natives"),
        r"C:\Users\Player\.dmc\natives"
    );
    assert_eq!(
        strip_safe_windows_verbatim(r"\\?\UNC\nas\mc\instances\inst1"),
        r"\\nas\mc\instances\inst1"
    );
    let long_seg = "a".repeat(250);
    let long_verbatim = format!(r"\\?\C:\{long_seg}");
    assert_eq!(strip_safe_windows_verbatim(&long_verbatim), long_verbatim);
    assert_eq!(
        strip_safe_windows_verbatim(r"\\?\C:\trailing_dot.\natives"),
        r"\\?\C:\trailing_dot.\natives"
    );

    let dir = tempdir().unwrap();
    let real_mount = dir.path().join("var_home/user/data");
    let real_game = real_mount.join("instances/inst_mount");
    fs::create_dir_all(&real_game).unwrap();
    let home_alias = dir.path().join("home_link");
    symlink(dir.path().join("var_home"), &home_alias).unwrap();

    // Pass `aliased_data` (NOT `real_mount`) to `SharedPool` as well (`#137-3`)!
    let aliased_data = home_alias.join("user/data");
    let aliased_game = aliased_data.join("instances/inst_mount");
    let pool = SharedPool::from_data_root(&aliased_data);
    let host = HostPlatform::current();
    let version = make_version_with_native(&pool, host);

    // Verify `verify_file_integrity` & `collect_missing_files` through symlinked mount ancestor (`#137-3`)!
    let rule_ctx = RuleContext::for_platform(host);
    let (_, native_art) = VersionJson::resolve_native_classifier_and_artifact(
        &version.libraries[0],
        host.os,
        host.arch,
    )
    .unwrap();
    let native_jar = pool
        .library_path(native_art.path.as_deref().unwrap())
        .unwrap();
    assert!(
        pool.verify_file(
            &native_jar,
            Some(native_art.size),
            Some(&native_art.sha1),
            true
        ),
        "SharedPool::verify_file must succeed when DataRoot sits under symlinked mount ancestor"
    );
    let missing = pool
        .collect_missing_files(&version, &[], None, &rule_ctx, true)
        .unwrap();
    assert!(
        missing.is_empty(),
        "collect_missing_files must not misclassify existing pool files under symlinked mount"
    );

    let isolated =
        prepare_natives_for_game_dir(&version, &pool, host, &aliased_game, Some("run_alias_01"))
            .expect("legitimate symlinked mount ancestor must succeed");
    assert!(isolated.exists());
    cleanup_isolated_natives_dir(&aliased_game, "run_alias_01");
    assert!(!isolated.exists());

    // `#137-2`: `open_or_create_trusted_root` directly beneath a symlinked mount (`home_alias/<new_sub>/natives` and `/tmp/<new>`).
    let newly_created =
        BoundDir::open_or_create_trusted_root(&home_alias.join("fresh_dir/nested/natives"))
            .expect("creating new subdirectories under symlinked mount root must succeed");
    assert!(newly_created.path().exists());

    let tmp_created_path = std::path::PathBuf::from(format!(
        "/tmp/dmc_trusted_root_test_{}/natives",
        ulid::Ulid::new()
    ));
    let tmp_bound = BoundDir::open_or_create_trusted_root(&tmp_created_path)
        .expect("creating new subdirectories under /tmp symlink must succeed");
    assert!(tmp_bound.path().exists());
    let _ = fs::remove_dir_all(tmp_created_path.parent().unwrap());

    // Target leaf itself is an existing symlink -> MUST still reject with `SandboxViolation`!
    let direct_link_game = aliased_data.join("instances/inst_direct_symlink");
    symlink(&real_game, &direct_link_game).unwrap();
    assert_eq!(
        BoundDir::open_or_create_trusted_root(&direct_link_game)
            .err()
            .unwrap()
            .code,
        crate::ErrorCode::SandboxViolation
    );
    let err =
        prepare_natives_for_game_dir(&version, &pool, host, &direct_link_game, None).unwrap_err();
    assert_eq!(err.code, crate::ErrorCode::SandboxViolation);
}

#[test]
fn failed_isolated_extraction_retires_only_its_run_directory() {
    let tmp = tempdir().unwrap();
    let host = HostPlatform::current();
    let pool = SharedPool::from_data_root(tmp.path());
    let version = make_version_with_native(&pool, host);
    let (_, archive) = VersionJson::resolve_native_classifier_and_artifact(
        &version.libraries[0],
        host.os,
        host.arch,
    )
    .unwrap();
    fs::write(
        pool.library_path(archive.path.as_ref().unwrap()).unwrap(),
        b"broken zip",
    )
    .unwrap();
    let sibling = tmp.path().join(".dmc/natives-runs/running");
    fs::create_dir_all(&sibling).unwrap();
    assert!(
        prepare_natives_for_game_dir(&version, &pool, host, tmp.path(), Some("failed")).is_err()
    );
    assert!(!tmp.path().join(".dmc/natives-runs/failed").exists());
    assert!(sibling.is_dir());
}
