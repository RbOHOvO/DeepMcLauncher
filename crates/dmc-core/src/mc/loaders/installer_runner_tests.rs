//! Forge / NeoForge 安装器处理器规划、内嵌库解包与 `Main-Class` 解析单元测试。

use std::fs::File;
use std::io::Write;

use tempfile::tempdir;
use zip::{write::SimpleFileOptions, ZipWriter};

use super::*;
use crate::mc::manifest::{ArtifactDownload, VersionDownloads};
use crate::types::HashSpec;

fn dummy_version(with_mappings: bool) -> VersionJson {
    VersionJson {
        id: "1.21.1".into(),
        inherits_from: None,
        main_class: "net.minecraft.client.main.Main".into(),
        assets: Some("17".into()),
        asset_index: None,
        downloads: Some(VersionDownloads {
            client: None,
            client_mappings: with_mappings.then(|| ArtifactDownload {
                path: None,
                sha1: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
                size: 1024,
                url: "https://piston-data.mojang.com/v1/objects/aa/client.txt".into(),
            }),
            server: None,
        }),
        java_version: None,
        libraries: Vec::new(),
        arguments: None,
        minecraft_arguments: None,
        version_type: Some("release".into()),
    }
}

#[test]
fn prepare_plan_extracts_embedded_maven_skips_server_and_pre_downloads_mojmaps() {
    let dir = tempdir().unwrap();
    let pool = SharedPool::from_data_root(dir.path());
    let installer = dir.path().join("neoforge-21.1.90-installer.jar");
    {
        let f = File::create(&installer).unwrap();
        let mut z = ZipWriter::new(f);
        z.start_file(
            "maven/net/neoforged/embedded/1.0/embedded-1.0.jar",
            SimpleFileOptions::default(),
        )
        .unwrap();
        z.write_all(b"embedded-jar-bytes").unwrap();
        z.start_file("data/client.lzma", SimpleFileOptions::default())
            .unwrap();
        z.write_all(b"lzma-patch").unwrap();
        z.start_file("install_profile.json", SimpleFileOptions::default())
            .unwrap();
        z.write_all(
            br#"{
                "data": {
                    "MOJMAPS": {"client": "[net.minecraft:client:1.21.1:mappings@txt]"},
                    "BINPATCH": {"client": "/data/client.lzma"},
                    "PATCHED": {"client": "[net.neoforged:neoforge:21.1.90:client]"}
                },
                "libraries": [
                    {"name": "net.neoforged.installertools:installertools:2.1.2"}
                ],
                "processors": [
                    {"sides": ["server"], "jar": "net.neoforged.installertools:installertools:2.1.2", "args": ["--task", "SERVER_ONLY"]},
                    {"jar": "net.neoforged.installertools:installertools:2.1.2", "args": ["--task", "DOWNLOAD_MOJMAPS", "--output", "{MOJMAPS}"]},
                    {"jar": "net.neoforged.installertools:installertools:2.1.2", "args": ["--task", "PATCH", "--apply", "{BINPATCH}", "--output", "{PATCHED}"]}
                ]
            }"#,
        )
        .unwrap();
        z.finish().unwrap();
    }

    let plan = prepare_installer_plan(
        &installer,
        LoaderKind::NeoForge,
        "1.21.1",
        "21.1.90",
        &dummy_version(true),
        &pool,
        dir.path(),
    )
    .unwrap();

    // 内嵌 maven/ 已被解包进共享池。
    assert!(pool
        .library_path("net/neoforged/embedded/1.0/embedded-1.0.jar")
        .unwrap()
        .is_file());
    // server-only 与 DOWNLOAD_MOJMAPS 均被跳过，仅剩 PATCH 步骤。
    assert_eq!(plan.steps.len(), 1);
    assert!(plan.steps[0].args.contains(&"--task".to_string()));
    assert!(plan.steps[0].args.contains(&"PATCH".to_string()));
    // 下载清单包含处理器工具库与预先接管的 Mojang client_mappings。
    assert_eq!(plan.download_items.len(), 2);
    assert!(plan
        .expected_outputs
        .iter()
        .any(|p| p.ends_with("neoforge-21.1.90-client.jar")));
}

#[test]
fn read_jar_main_class_handles_manifest_line_continuation() {
    let dir = tempdir().unwrap();
    let jar = dir.path().join("tool.jar");
    {
        let f = File::create(&jar).unwrap();
        let mut z = ZipWriter::new(f);
        z.start_file("META-INF/MANIFEST.MF", SimpleFileOptions::default())
            .unwrap();
        z.write_all(b"Manifest-Version: 1.0\r\nMain-Class: net.neoforged.installertools.\r\n ConsoleTool\r\n")
            .unwrap();
        z.finish().unwrap();
    }
    let main = read_jar_main_class(&jar).unwrap();
    assert_eq!(main, "net.neoforged.installertools.ConsoleTool");
}

#[test]
fn prepare_plan_with_verify_hashes_detects_non_empty_corrupted_processor_output() {
    use sha1::Digest;

    let dir = tempdir().unwrap();
    let pool = SharedPool::from_data_root(dir.path());
    let valid_client_bytes = {
        let mut buf = std::io::Cursor::new(Vec::new());
        let mut z = ZipWriter::new(&mut buf);
        z.start_file("ok.txt", SimpleFileOptions::default())
            .unwrap();
        z.write_all(b"clean-patched-client").unwrap();
        z.finish().unwrap();
        buf.into_inner()
    };
    let valid_sha1 = hex::encode(sha1::Sha1::digest(&valid_client_bytes));

    let installer = dir.path().join("neoforge-21.1.90-installer.jar");
    {
        let f = File::create(&installer).unwrap();
        let mut z = ZipWriter::new(f);
        z.start_file("install_profile.json", SimpleFileOptions::default())
            .unwrap();
        let profile_json = serde_json::json!({
            "data": {
                "PATCHED": {"client": "[net.neoforged:neoforge:21.1.90:client]"},
                "PATCHED_SHA": {"client": format!("'{valid_sha1}'")}
            },
            "libraries": [],
            "processors": [
                {
                    "jar": "net.neoforged.installertools:installertools:2.1.2",
                    "args": ["--task", "PATCH", "--output", "{PATCHED}"],
                    "outputs": {
                        "{PATCHED}": "{PATCHED_SHA}"
                    }
                }
            ]
        });
        z.write_all(profile_json.to_string().as_bytes()).unwrap();
        z.finish().unwrap();
    }

    let out_path = pool
        .library_path("net/neoforged/neoforge/21.1.90/neoforge-21.1.90-client.jar")
        .unwrap();
    std::fs::create_dir_all(out_path.parent().unwrap()).unwrap();
    std::fs::write(&out_path, &valid_client_bytes).unwrap();
    let stamp_path = pool
        .libraries_dir()
        .join(".dmc-installer-stamps")
        .join("neoforge-1.21.1-21.1.90.ok");
    std::fs::create_dir_all(stamp_path.parent().unwrap()).unwrap();
    std::fs::write(&stamp_path, format!("{}\n", out_path.display())).unwrap();

    // 1. Clean output + valid stamp -> both fast mode and verify_hashes=true return noop plan.
    let clean_plan = prepare_installer_plan_with_options(
        &installer,
        LoaderKind::NeoForge,
        "1.21.1",
        "21.1.90",
        &dummy_version(false),
        &pool,
        dir.path(),
        true,
    )
    .unwrap();
    assert!(clean_plan.is_noop());

    // 2. Corrupt output with non-empty bytes while stamp still exists!
    std::fs::write(&out_path, b"corrupted-non-empty-artifact").unwrap();
    let fast_plan = prepare_installer_plan_with_options(
        &installer,
        LoaderKind::NeoForge,
        "1.21.1",
        "21.1.90",
        &dummy_version(false),
        &pool,
        dir.path(),
        false,
    )
    .unwrap();
    assert!(
        fast_plan.is_noop(),
        "launch fast-path skips hash recomputation"
    );

    let verify_plan = prepare_installer_plan_with_options(
        &installer,
        LoaderKind::NeoForge,
        "1.21.1",
        "21.1.90",
        &dummy_version(false),
        &pool,
        dir.path(),
        true,
    )
    .unwrap();
    assert_eq!(
        verify_plan.steps.len(),
        1,
        "verify_hashes=true must replan corrupted non-empty processor output"
    );
}

#[tokio::test]
async fn locally_verified_installer_succeeds_offline_and_corrupted_sha1less_extra_jar_is_not_skipped(
) {
    use crate::mc::loaders::{
        neoforge::neoforge_installer_rel_path, verify_and_record_installer_archive,
        verify_cached_installer_offline, NeoForgeLoader,
    };
    use crate::types::LoaderInstallRequest;
    use sha2::{Digest, Sha256};

    let dir = tempdir().unwrap();
    let pool = SharedPool::from_data_root(dir.path());
    let rel = neoforge_installer_rel_path("21.1.90").unwrap();
    let cached_installer = pool.library_path(&rel).unwrap();
    std::fs::create_dir_all(cached_installer.parent().unwrap()).unwrap();

    // 1. Build valid installer JAR with `version.json` and record verified SHA-256 sidecar.
    let mut jar_buf = Vec::new();
    {
        let mut z = ZipWriter::new(std::io::Cursor::new(&mut jar_buf));
        z.start_file("version.json", SimpleFileOptions::default())
            .unwrap();
        z.write_all(
            br#"{"mainClass":"cpw.mods.bootstraplauncher.BootstrapLauncher","libraries":[]}"#,
        )
        .unwrap();
        z.finish().unwrap();
    }
    std::fs::write(&cached_installer, &jar_buf).unwrap();
    let expected_sha256 = HashSpec::Sha256(hex::encode(Sha256::digest(&jar_buf)));
    let pool_root = pool.pool_root().to_path_buf();
    verify_and_record_installer_archive(&pool_root, &rel, &cached_installer, &expected_sha256)
        .await
        .unwrap();

    // Offline hit via `verify_cached_installer_offline` & `NeoForgeLoader` pointing at dead port!
    let offline_hit =
        verify_cached_installer_offline(&pool_root, LoaderKind::NeoForge, "1.21.1", "21.1.90")
            .await
            .unwrap();
    assert_eq!(offline_hit.as_deref(), Some(cached_installer.as_path()));

    let dead_loader = NeoForgeLoader::with_base_url(reqwest::Client::new(), "http://127.0.0.1:1")
        .with_official_base_url("http://127.0.0.1:1");
    let req = LoaderInstallRequest {
        mc_version: "1.21.1".into(),
        loader_version: "21.1.90".into(),
        pool_dir: pool_root,
        java_path: None,
    };
    let resolved = dead_loader
        .install_profile_with_installer(&req, CancellationToken::new())
        .await
        .expect("offline launch must succeed from locally verified installer sidecar");
    assert_eq!(
        resolved.verified_installer_path.as_deref(),
        Some(cached_installer.as_path())
    );
    assert!(
        dead_loader
            .install_profile_with_installer_options(&req, true, CancellationToken::new())
            .await
            .is_err(),
        "force_online_reverify=true must contact official Maven"
    );

    // 2. P1-B: A step with intact SHA-1 `--slim` output AND corrupted SHA1-less `--extra` JAR must NOT be skipped!
    let slim_bytes = b"VALID_SLIM_BYTES";
    let slim_sha1 = {
        use sha1::Digest as _;
        hex::encode(sha1::Sha1::digest(slim_bytes))
    };
    let slim_out = pool
        .library_path("net/minecraft/client/1.21.1/client-slim.jar")
        .unwrap();
    let extra_out = pool
        .library_path("net/minecraft/client/1.21.1/client-extra.jar")
        .unwrap();
    std::fs::create_dir_all(slim_out.parent().unwrap()).unwrap();
    std::fs::write(&slim_out, slim_bytes).unwrap();
    std::fs::write(&extra_out, b"corrupted-not-a-valid-zip").unwrap();

    let step = super::ProcessorStep {
        label: "test:processor:1.0".into(),
        jar_path: pool
            .library_path("test/processor/1.0/processor-1.0.jar")
            .unwrap(),
        classpath: Vec::new(),
        args: vec![
            "--slim".into(),
            slim_out.to_string_lossy().into_owned(),
            "--extra".into(),
            extra_out.to_string_lossy().into_owned(),
        ],
        outputs: vec![(slim_out, slim_sha1)],
        arg_outputs: vec![extra_out],
    };
    assert!(
        !super::step_outputs_intact(&pool, &step, &std::collections::BTreeMap::new()),
        "corrupted SHA1-less --extra JAR must not be treated as intact"
    );
}

#[test]
fn installer_data_rejects_nonportable_members_before_opening_zip_entry() {
    let dir = tempdir().unwrap();
    let pool = SharedPool::from_data_root(dir.path());
    let path = dir.path().join("installer.jar");
    ZipWriter::new(File::create(&path).unwrap())
        .finish()
        .unwrap();
    let mut zip = zip::ZipArchive::new(std::io::BufReader::new(File::open(path).unwrap())).unwrap();
    let mut temp = None;
    for raw in [
        "//etc/passwd",
        r"/\abs",
        "C:/foo",
        "/C:/foo",
        "../escape",
        "/../escape",
        "/./file",
        "/a/./b",
        "/a\0b",
        "/",
    ] {
        let err =
            profile::resolve_data_value(raw, &pool, &mut zip, dir.path(), &mut temp).unwrap_err();
        assert_eq!(err.code, crate::ErrorCode::SandboxViolation, "{raw:?}");
    }
    assert!(temp.is_none());
}

#[cfg(unix)]
#[test]
fn installer_data_does_not_follow_a_link_in_its_bound_temp_directory() {
    let root = tempdir().unwrap();
    let pool = SharedPool::from_data_root(root.path());
    let path = root.path().join("installer.jar");
    let mut zip = ZipWriter::new(File::create(&path).unwrap());
    for name in ["data/first", "nested/file"] {
        zip.start_file(name, SimpleFileOptions::default()).unwrap();
        zip.write_all(b"fixture").unwrap();
    }
    zip.finish().unwrap();
    let mut archive =
        zip::ZipArchive::new(std::io::BufReader::new(File::open(path).unwrap())).unwrap();
    let mut temp = None;
    profile::resolve_data_value("/data/first", &pool, &mut archive, root.path(), &mut temp)
        .unwrap();
    let outside = root.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    std::os::unix::fs::symlink(&outside, temp.as_ref().unwrap().path().join("nested")).unwrap();
    let err =
        profile::resolve_data_value("/nested/file", &pool, &mut archive, root.path(), &mut temp)
            .unwrap_err();
    assert_eq!(err.code, crate::ErrorCode::SandboxViolation);
    assert!(!outside.join("file").exists());
}

#[test]
fn legacy_universal_replaces_equal_size_corruption_and_preserves_last_good_copy() {
    let dir = tempdir().unwrap();
    let pool = SharedPool::from_data_root(dir.path());
    let installer = dir.path().join("installer.jar");
    let profile =
        br#"{"install":{"filePath":"universal.jar","path":"net.minecraftforge:forge:1"}}"#;
    let write_installer = |member| {
        let mut zip = ZipWriter::new(File::create(&installer).unwrap());
        zip.start_file("install_profile.json", SimpleFileOptions::default())
            .unwrap();
        zip.write_all(profile).unwrap();
        if member {
            zip.start_file("universal.jar", SimpleFileOptions::default())
                .unwrap();
            zip.write_all(b"valid").unwrap();
        }
        zip.finish().unwrap();
    };
    let prepare = || {
        prepare_installer_plan(
            &installer,
            LoaderKind::Forge,
            "1.12.2",
            "1",
            &dummy_version(false),
            &pool,
            dir.path(),
        )
    };
    write_installer(true);
    prepare().unwrap();
    let dest = pool
        .library_path("net/minecraftforge/forge/1/forge-1-universal.jar")
        .unwrap();
    std::fs::write(&dest, b"stale").unwrap();
    prepare().unwrap();
    assert_eq!(std::fs::read(&dest).unwrap(), b"valid");
    write_installer(false);
    assert!(prepare().is_err());
    assert_eq!(std::fs::read(dest).unwrap(), b"valid");
}
