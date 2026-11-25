//! Java 探测、动态版本匹配（Java 8..25+ 与 Rosetta 2）及安全解压校验单元测试集（共 8 项）。
//! Unit tests for Java probing, version/arch matching, and verified archive extraction.

use std::fs::File;
use std::io::Write;
use std::path::PathBuf;

use super::archive::compute_file_sha256;
use super::*;
use crate::error::ErrorCode;
use crate::types::{JavaInstallSource, JavaRuntimeInfo, TargetArch};

fn sample_java(major: u32, arch: TargetArch, managed: bool) -> JavaRuntimeInfo {
    JavaRuntimeInfo {
        path: PathBuf::from(format!("/opt/jdk-{major}-{arch:?}/bin/java")),
        major_version: major,
        full_version: format!("{major}.0.1"),
        arch,
        vendor: "Eclipse Adoptium".to_string(),
        managed_by_dmc: managed,
    }
}

#[test]
fn mc_26_1_matches_java_25_and_arm64_on_apple_silicon() {
    let req = JavaMatchRequest {
        mc_version: "26.1".to_string(),
        required_java_major: 25,
        mojang_component: Some("java-runtime-epsilon".to_string()),
        host: HostPlatform::new(HostOs::MacOs, TargetArch::Arm64),
    };
    let plan = plan_java_runtime(&req, &[]).expect("plan java 25");
    assert_eq!(plan.required_major, 25);
    assert_eq!(plan.target_arch, TargetArch::Arm64);
    assert!(!plan.requires_rosetta);
    assert!(plan.existing_match.is_none());
    assert_eq!(plan.download_source, Some(JavaInstallSource::MojangRuntime));
    assert_eq!(plan.component_name.as_deref(), Some("java-runtime-epsilon"));
}

#[test]
fn apple_silicon_selects_arm64_for_1_21_1_and_x86_64_rosetta_for_1_18_2() {
    let apple_silicon = HostPlatform::new(HostOs::MacOs, TargetArch::Arm64);
    let installed = vec![
        sample_java(21, TargetArch::Arm64, true),
        sample_java(17, TargetArch::X86_64, false),
        sample_java(17, TargetArch::Arm64, true),
    ];

    let req_121 = JavaMatchRequest {
        mc_version: "1.21.1".to_string(),
        required_java_major: 21,
        mojang_component: Some("java-runtime-delta".to_string()),
        host: apple_silicon,
    };
    let plan_121 = plan_java_runtime(&req_121, &installed).expect("plan 1.21.1");
    assert_eq!(plan_121.target_arch, TargetArch::Arm64);
    assert!(!plan_121.requires_rosetta);
    assert_eq!(
        plan_121.existing_match.as_ref().map(|j| j.arch),
        Some(TargetArch::Arm64)
    );
    assert!(plan_121.download_source.is_none());

    let req_118 = JavaMatchRequest {
        mc_version: "1.18.2".to_string(),
        required_java_major: 17,
        mojang_component: Some("java-runtime-beta".to_string()),
        host: apple_silicon,
    };
    let plan_118 = plan_java_runtime(&req_118, &installed).expect("plan 1.18.2");
    assert_eq!(plan_118.target_arch, TargetArch::X86_64);
    assert!(plan_118.requires_rosetta);
    assert_eq!(
        plan_118.existing_match.as_ref().map(|j| j.arch),
        Some(TargetArch::X86_64)
    );

    let missing_rosetta = RosettaStatus::Missing {
        install_command: ROSETTA_INSTALL_CMD.to_string(),
    };
    let err = ensure_rosetta_ready(&plan_118, &missing_rosetta)
        .expect_err("missing rosetta must return install hint");
    assert!(err
        .hint
        .as_deref()
        .unwrap_or_default()
        .contains("softwareupdate --install-rosetta"));
}

#[test]
fn mc_1_12_2_matches_java_8_and_prefers_managed_runtime() {
    let win = HostPlatform::new(HostOs::Windows, TargetArch::X86_64);
    let installed = vec![
        sample_java(8, TargetArch::X86_64, false),
        sample_java(8, TargetArch::X86_64, true),
    ];
    let req = JavaMatchRequest {
        mc_version: "1.12.2".to_string(),
        required_java_major: 8,
        mojang_component: Some("jre-legacy".to_string()),
        host: win,
    };
    let plan = plan_java_runtime(&req, &installed).expect("plan 1.12.2");
    assert_eq!(plan.required_major, 8);
    assert_eq!(plan.target_arch, TargetArch::X86_64);
    assert!(!plan.requires_rosetta);
    assert!(
        plan.existing_match
            .expect("should match java 8")
            .managed_by_dmc
    );
}

#[test]
fn parses_legacy_and_modern_java_versions() {
    assert_eq!(parse_java_major_from_version_str("1.8.0_412"), Some(8));
    assert_eq!(parse_java_major_from_version_str("1.7.0_80"), Some(7));
    assert_eq!(parse_java_major_from_version_str("17.0.12"), Some(17));
    assert_eq!(parse_java_major_from_version_str("21.0.5"), Some(21));
    assert_eq!(parse_java_major_from_version_str("25.0.1"), Some(25));
    assert_eq!(parse_java_major_from_version_str("25-ea"), Some(25));
    assert_eq!(parse_java_major_from_version_str("29.0.1+10"), Some(29));
    assert_eq!(parse_java_major_from_version_str(""), None);
}

#[test]
fn parses_java_version_command_outputs() {
    let java8 = r#"java version "1.8.0_412"
Java(TM) SE Runtime Environment (build 1.8.0_412-b08)
Java HotSpot(TM) 64-Bit Server VM (build 25.412-b08, mixed mode)"#;
    let p8 = parse_java_version_output(java8).expect("parse java 8");
    assert_eq!(p8.major_version, 8);
    assert_eq!(p8.full_version, "1.8.0_412");
    assert_eq!(p8.vendor, "Oracle");

    let java21 = r#"Property settings:
    java.vendor = Eclipse Adoptium
    java.version = 21.0.5
    os.arch = aarch64
openjdk version "21.0.5" 2024-10-15 LTS
OpenJDK Runtime Environment Temurin-21.0.5+11 (build 21.0.5+11-LTS)"#;
    let p21 = parse_java_version_output(java21).expect("parse java 21");
    assert_eq!(p21.major_version, 21);
    assert_eq!(p21.full_version, "21.0.5");
    assert_eq!(p21.arch, Some(TargetArch::Arm64));
    assert_eq!(p21.vendor, "Eclipse Adoptium");

    let java25 = r#"Property settings:
    java.vendor = Eclipse Adoptium
    java.version = 25.0.1
    os.arch = x86_64
openjdk version "25.0.1" 2025-10-21 LTS"#;
    let p25 = parse_java_version_output(java25).expect("parse java 25");
    assert_eq!(p25.major_version, 25);
    assert_eq!(p25.full_version, "25.0.1");
    assert_eq!(p25.arch, Some(TargetArch::X86_64));
}

#[test]
fn rosetta_status_not_applicable_off_apple_silicon() {
    let win = HostPlatform::new(HostOs::Windows, TargetArch::X86_64);
    assert_eq!(detect_rosetta_status(win), RosettaStatus::NotApplicable);

    let intel_mac = HostPlatform::new(HostOs::MacOs, TargetArch::X86_64);
    assert_eq!(
        detect_rosetta_status(intel_mac),
        RosettaStatus::NotApplicable
    );
}

#[test]
fn resolves_mojang_catalog_and_builds_adoptium_urls() {
    let json = r#"{
        "mac-os-arm64": {
            "java-runtime-delta": [
                {
                    "manifest": { "sha1": "abc123", "size": 100, "url": "https://example.test/delta.json" },
                    "version": { "name": "21.0.5", "released": "2024-10-15T00:00:00+00:00" }
                }
            ],
            "java-runtime-epsilon": [
                {
                    "manifest": { "sha1": "def456", "size": 200, "url": "https://example.test/epsilon.json" },
                    "version": { "name": "25.0.1", "released": "2025-10-21T00:00:00+00:00" }
                }
            ]
        }
    }"#;
    let catalog: MojangRuntimeCatalog = serde_json::from_str(json).expect("parse catalog");

    let (comp, entry) = catalog
        .resolve_entry(HostOs::MacOs, TargetArch::Arm64, None, 25)
        .unwrap()
        .expect("resolve java 25 by version");
    assert_eq!(comp, "java-runtime-epsilon");
    assert_eq!(entry.manifest.url, "https://example.test/epsilon.json");
    let error = catalog
        .resolve_entry(
            HostOs::MacOs,
            TargetArch::Arm64,
            Some("java-runtime-delta"),
            25,
        )
        .unwrap_err();
    assert_eq!(error.code, crate::ErrorCode::InvalidParams);

    let url = adoptium_binary_url(25, HostOs::MacOs, TargetArch::Arm64);
    assert!(url.contains("/25/ga/mac/aarch64/jre/hotspot/normal/eclipse"));
}

#[test]
fn extracts_verified_zip_runtime_and_sets_permissions() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let zip_path = tmp.path().join("jre25.zip");
    {
        let file = File::create(&zip_path).expect("create zip");
        let mut writer = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default();
        writer
            .start_file("jdk-25/bin/java", options)
            .expect("start entry");
        writer
            .write_all(b"#!/bin/sh\necho java 25\n")
            .expect("write");
        writer
            .start_file("jdk-25/lib/jspawnhelper", options)
            .expect("start jspawnhelper");
        writer
            .write_all(b"#!/bin/sh\necho helper\n")
            .expect("write jspawnhelper");
        writer.finish().expect("finish zip");
    }

    let sha256 = compute_file_sha256(&zip_path).expect("hash zip");
    let dest = runtime_install_dir(tmp.path(), "java-runtime-epsilon", TargetArch::Arm64);

    let java_bin = extract_verified_runtime_archive(
        &zip_path,
        Some(&sha256),
        ArchiveFormat::Zip,
        &dest,
        HostOs::MacOs,
    )
    .expect("extract verified zip");
    assert!(java_bin.is_file());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&java_bin)
            .expect("meta")
            .permissions()
            .mode();
        assert_ne!(mode & 0o111, 0, "java binary must be executable on Unix");
        let helper = dest.join("jdk-25/lib/jspawnhelper");
        let helper_mode = std::fs::metadata(&helper)
            .expect("jspawnhelper meta")
            .permissions()
            .mode();
        assert_ne!(
            helper_mode & 0o111,
            0,
            "lib/jspawnhelper must be executable on Unix"
        );
    }

    // Bad SHA-256 must be rejected and preserve existing `dest`.
    let bad = extract_verified_runtime_archive(
        &zip_path,
        Some("0000000000000000000000000000000000000000000000000000000000000000"),
        ArchiveFormat::Zip,
        &dest,
        HostOs::MacOs,
    )
    .expect_err("bad sha256 must fail");
    assert_eq!(bad.code, ErrorCode::HashMismatch);
    assert!(java_bin.is_file());
}

#[test]
fn rejects_32bit_arch_prefers_specific_vendor_and_orders_versions_numerically() {
    // Regression A10③: 32-bit x86/i686 must never be mislabeled as 64-bit X86_64.
    for arch32 in ["x86", "i386", "i686", "arm", "armv7l"] {
        let out = format!(
            "Property settings:\n    java.version = 1.8.0_412\n    os.arch = {arch32}\njava version \"1.8.0_412\""
        );
        assert!(
            parse_java_version_output(&out).is_none(),
            "32-bit os.arch={arch32} must be rejected"
        );
    }

    // Regression A10③: plain `java -version` without property lines still detects Temurin/Zulu over first-line `openjdk`.
    let plain_temurin = r#"openjdk version "21.0.10" 2026-01-20 LTS
OpenJDK Runtime Environment Temurin-21.0.10+7 (build 21.0.10+7-LTS)
OpenJDK 64-Bit Server VM Temurin-21.0.10+7 (build 21.0.10+7-LTS, mixed mode)"#;
    let parsed = parse_java_version_output(plain_temurin).expect("parse plain temurin");
    assert_eq!(parsed.vendor, "Eclipse Adoptium");
    assert_eq!(parsed.full_version, "21.0.10");

    // Regression A10③: numeric version ordering (`21.0.10 > 21.0.9`, `25 > 25-ea`).
    let mut j9 = sample_java(21, TargetArch::Arm64, true);
    j9.full_version = "21.0.9".to_string();
    let mut j10 = sample_java(21, TargetArch::Arm64, true);
    j10.full_version = "21.0.10".to_string();

    let req = JavaMatchRequest {
        mc_version: "1.21.1".to_string(),
        required_java_major: 21,
        mojang_component: None,
        host: HostPlatform::new(HostOs::MacOs, TargetArch::Arm64),
    };
    let plan = plan_java_runtime(&req, &[j9, j10]).expect("plan 21");
    assert_eq!(
        plan.existing_match.expect("matched").full_version,
        "21.0.10"
    );
    assert_eq!(
        compare_java_version_strings("25", "25-ea"),
        std::cmp::Ordering::Greater
    );
}

#[tokio::test]
async fn mojang_runtime_manifest_blocks_symlink_escape_and_installs_concurrently() {
    use axum::{routing::get, Router};
    use sha1::{Digest as _, Sha1};
    use std::collections::BTreeMap;
    use tokio_util::sync::CancellationToken;

    let java_bytes = b"#!/bin/sh\necho mojang-java\n";
    let java_sha1 = hex::encode(Sha1::digest(java_bytes));

    let router = Router::new().route(
        "/bin/java",
        get(|| async { &b"#!/bin/sh\necho mojang-java\n"[..] }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock");
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    let tmp = tempfile::tempdir().expect("tempdir");
    let evil_dest = tmp.path().join("evil_runtime");
    let client = crate::net::NetClient::default().http().clone();

    // Regression A10①: symlink target escaping `dest_dir` must fail with SandboxViolation and leave no `evil_dest`.
    let mut evil_files = BTreeMap::new();
    evil_files.insert(
        "bin/escape".to_string(),
        MojangRuntimeFileEntry {
            entry_type: "link".to_string(),
            executable: false,
            target: Some("../../../etc/passwd".to_string()),
            downloads: None,
        },
    );
    let evil_err = install_mojang_runtime_manifest(
        &client,
        &MojangRuntimeFileManifest { files: evil_files },
        &evil_dest,
        HostOs::Linux,
        CancellationToken::new(),
    )
    .await
    .expect_err("escaping symlink must fail");
    assert_eq!(evil_err.code, ErrorCode::SandboxViolation);
    assert!(!evil_dest.exists());

    // Valid manifest with internal relative symlink succeeds atomically.
    let good_dest = tmp.path().join("good_runtime");
    let mut good_files = BTreeMap::new();
    good_files.insert(
        "Contents/Home/bin/java".to_string(),
        MojangRuntimeFileEntry {
            entry_type: "file".to_string(),
            executable: true,
            target: None,
            downloads: Some(MojangRuntimeFileDownloads {
                raw: MojangRuntimeManifestRef {
                    sha1: java_sha1,
                    size: java_bytes.len() as u64,
                    url: format!("http://{addr}/bin/java"),
                },
            }),
        },
    );
    good_files.insert(
        "Contents/MacOS/java_link".to_string(),
        MojangRuntimeFileEntry {
            entry_type: "link".to_string(),
            executable: false,
            target: Some("../Home/bin/java".to_string()),
            downloads: None,
        },
    );
    let installed_java = install_mojang_runtime_manifest(
        &client,
        &MojangRuntimeFileManifest { files: good_files },
        &good_dest,
        HostOs::MacOs,
        CancellationToken::new(),
    )
    .await
    .expect("valid mojang manifest installs cleanly");
    assert!(installed_java.is_file());

    srv.abort();
}

fn append_tar_file(
    builder: &mut tar::Builder<flate2::write::GzEncoder<File>>,
    path: &str,
    data: &[u8],
) {
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(tar::EntryType::Regular);
    header.set_size(data.len() as u64);
    header.set_mode(0o755);
    header.set_cksum();
    builder
        .append_data(&mut header, path, data)
        .expect("append regular tar entry");
}

fn append_tar_link(
    builder: &mut tar::Builder<flate2::write::GzEncoder<File>>,
    entry_type: tar::EntryType,
    path: &str,
    target: &str,
) {
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(entry_type);
    header.set_size(0);
    header.set_mode(0o777);
    header.set_cksum();
    builder
        .append_link(&mut header, path, target)
        .expect("append link tar entry");
}

#[test]
fn targz_blocks_two_hop_symlink_escape_chained_symlinks_and_hardlinks() {
    use flate2::write::GzEncoder;
    use flate2::Compression;

    let tmp = tempfile::tempdir().expect("tempdir");
    let sandbox_root = tmp.path().join("sandbox");
    let nested_dest = sandbox_root.join("deep").join("runtime");

    // 1. Two-hop symlink escape (`sub/loop -> ..`, `sub/loop/out -> ../..`, `out/pwned`).
    let two_hop_tgz = tmp.path().join("evil_two_hop.tar.gz");
    {
        let enc = GzEncoder::new(File::create(&two_hop_tgz).unwrap(), Compression::fast());
        let mut tar = tar::Builder::new(enc);
        append_tar_link(&mut tar, tar::EntryType::Symlink, "sub/loop", "..");
        append_tar_link(&mut tar, tar::EntryType::Symlink, "sub/loop/out", "../..");
        append_tar_file(&mut tar, "out/pwned", b"HOST_PWNED");
        append_tar_file(&mut tar, "bin/java", b"#!/bin/sh\necho java\n");
        tar.into_inner().unwrap().finish().unwrap();
    }

    let err_two_hop = extract_verified_runtime_archive(
        &two_hop_tgz,
        None,
        ArchiveFormat::TarGz,
        &nested_dest,
        HostOs::Linux,
    )
    .expect_err("two-hop tar symlink escape must fail");
    assert_eq!(err_two_hop.code, ErrorCode::SandboxViolation);
    assert!(
        !nested_dest.exists(),
        "failed extraction must not leave dest_dir"
    );
    assert!(
        !sandbox_root.join("pwned").exists(),
        "must never write outside staging"
    );
    assert!(
        !sandbox_root.join("deep/pwned").exists(),
        "must never write into parent"
    );
    assert!(
        !tmp.path().join("pwned").exists(),
        "must never write into tmp root"
    );

    // 2. Reverse-ordered two-hop symlink (`sub/loop/out -> ../..` BEFORE `sub/loop -> ..`).
    let rev_tgz = tmp.path().join("evil_rev_two_hop.tar.gz");
    {
        let enc = GzEncoder::new(File::create(&rev_tgz).unwrap(), Compression::fast());
        let mut tar = tar::Builder::new(enc);
        append_tar_link(&mut tar, tar::EntryType::Symlink, "sub/loop/out", "../..");
        append_tar_link(&mut tar, tar::EntryType::Symlink, "sub/loop", "..");
        append_tar_file(&mut tar, "bin/java", b"#!/bin/sh\necho java\n");
        tar.into_inner().unwrap().finish().unwrap();
    }
    let err_rev = extract_verified_runtime_archive(
        &rev_tgz,
        None,
        ArchiveFormat::TarGz,
        &nested_dest,
        HostOs::Linux,
    )
    .expect_err("reverse two-hop symlink must fail");
    assert_eq!(err_rev.code, ErrorCode::SandboxViolation);
    assert!(!nested_dest.exists());

    // 3. Hard-link entry (`EntryType::Link`) must be rejected immediately with SandboxViolation.
    let hardlink_tgz = tmp.path().join("evil_hardlink.tar.gz");
    {
        let enc = GzEncoder::new(File::create(&hardlink_tgz).unwrap(), Compression::fast());
        let mut tar = tar::Builder::new(enc);
        append_tar_file(&mut tar, "bin/java", b"#!/bin/sh\necho java\n");
        append_tar_link(&mut tar, tar::EntryType::Link, "bin/hard_java", "bin/java");
        tar.into_inner().unwrap().finish().unwrap();
    }
    let err_hard = extract_verified_runtime_archive(
        &hardlink_tgz,
        None,
        ArchiveFormat::TarGz,
        &nested_dest,
        HostOs::Linux,
    )
    .expect_err("hard-link tar entry must fail");
    assert_eq!(err_hard.code, ErrorCode::SandboxViolation);
    assert!(!nested_dest.exists());

    // 4. Legitimate `.tar.gz` with internal relative symlink still extracts cleanly.
    let good_tgz = tmp.path().join("good_jdk25.tar.gz");
    {
        let enc = GzEncoder::new(File::create(&good_tgz).unwrap(), Compression::fast());
        let mut tar = tar::Builder::new(enc);
        append_tar_file(
            &mut tar,
            "jdk-25/Contents/Home/bin/java",
            b"#!/bin/sh\necho ok\n",
        );
        append_tar_link(
            &mut tar,
            tar::EntryType::Symlink,
            "jdk-25/Contents/MacOS/libjli.dylib",
            "../Home/bin/java",
        );
        tar.into_inner().unwrap().finish().unwrap();
    }
    let ok_java = extract_verified_runtime_archive(
        &good_tgz,
        None,
        ArchiveFormat::TarGz,
        &nested_dest,
        HostOs::MacOs,
    )
    .expect("legitimate .tar.gz with confined symlink must extract");
    assert!(ok_java.is_file());
}

#[tokio::test]
async fn mojang_error_and_cancel_await_staging_cleanup() {
    use tokio_util::sync::CancellationToken;

    let temp = tempfile::tempdir().unwrap();
    let dest = temp.path().join("runtime");
    std::fs::create_dir(&dest).unwrap();
    std::fs::write(dest.join("old"), b"keep").unwrap();
    let client = reqwest::Client::new();
    let manifest = serde_json::from_str(
        r#"{"files":{"bin":{"type":"directory"},"z":{"type":"link","target":"../unsafe"}}}"#,
    )
    .unwrap();
    let err = install_mojang_runtime_manifest(
        &client,
        &manifest,
        &dest,
        HostOs::Linux,
        CancellationToken::new(),
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, crate::ErrorCode::SandboxViolation);
    assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 1);

    let cancel = CancellationToken::new();
    let manifest = serde_json::from_str(r#"{"files":{"bin":{"type":"directory"}}}"#).unwrap();
    let install =
        install_mojang_runtime_manifest(&client, &manifest, &dest, HostOs::Linux, cancel.clone());
    // 第一次轮询已提交创建 staging 的阻塞任务，随后取消，验证返回时已清理。
    let (result, ()) = tokio::join!(biased; install, async { cancel.cancel() });
    assert_eq!(result.unwrap_err().code, crate::ErrorCode::Cancelled);
    assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 1);
    assert_eq!(std::fs::read(dest.join("old")).unwrap(), b"keep");
}
