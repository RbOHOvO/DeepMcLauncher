//! 整合包解析、多格式识别与防 Zip Slip 解包离线单元测试。

use std::io::Write;
use tempfile::TempDir;
use zip::write::SimpleFileOptions;
use zip::ZipWriter;

use super::*;
use crate::error::ErrorCode;
use crate::types::LoaderKind;

fn write_zip(path: &Path, entries: &[(&str, &[u8])]) {
    let file = std::fs::File::create(path).unwrap();
    let mut zip = ZipWriter::new(file);
    let opts = SimpleFileOptions::default();
    for (name, data) in entries {
        zip.start_file(*name, opts).unwrap();
        zip.write_all(data).unwrap();
    }
    zip.finish().unwrap();
}

#[test]
fn parses_and_extracts_modrinth_mrpack_with_client_override_precedence() {
    let dir = TempDir::new().unwrap();
    let pack = dir.path().join("demo.mrpack");
    let index = serde_json::json!({
        "formatVersion": 1,
        "game": "minecraft",
        "versionId": "1.2.0",
        "name": "DeepTech Pack",
        "summary": "Industrial pack",
        "dependencies": {
            "minecraft": "1.21.8",
            "fabric-loader": "0.16.14"
        },
        "files": [
            {
                "path": "mods/sodium.jar",
                "hashes": { "sha1": "a".repeat(40), "sha512": "b".repeat(128) },
                "env": { "client": "required", "server": "unsupported" },
                "downloads": ["https://cdn.modrinth.com/data/sodium.jar"],
                "fileSize": 1024
            },
            {
                "path": "mods/server-only.jar",
                "hashes": { "sha1": "c".repeat(40) },
                "env": { "client": "unsupported", "server": "required" },
                "downloads": ["https://cdn.modrinth.com/data/server.jar"],
                "fileSize": 512
            }
        ]
    });
    write_zip(
        &pack,
        &[
            ("modrinth.index.json", index.to_string().as_bytes()),
            ("overrides/config/demo.toml", b"mode = \"base\""),
            ("client-overrides/config/demo.toml", b"mode = \"client\""),
            ("overrides/options.txt", b"fov:90\n"),
        ],
    );

    let parsed = parse_modpack_archive(&pack).unwrap();
    assert_eq!(parsed.preview.format, ModpackFormat::Modrinth);
    assert_eq!(parsed.preview.name, "DeepTech Pack");
    assert_eq!(parsed.preview.mc_version, "1.21.8");
    assert_eq!(parsed.preview.loader, LoaderKind::Fabric);
    assert_eq!(parsed.preview.loader_version, "0.16.14");
    assert_eq!(parsed.preview.remote_file_count, 1);
    assert_eq!(parsed.preview.override_file_count, 3);
    assert_eq!(parsed.remote_files[0].rel_path, "mods/sodium.jar");

    let target = dir.path().join("inst");
    std::fs::create_dir_all(&target).unwrap();
    let count = extract_modpack_overrides(&pack, &parsed.override_prefixes, &target).unwrap();
    assert_eq!(count, 3);
    assert_eq!(
        std::fs::read_to_string(target.join("config/demo.toml")).unwrap(),
        "mode = \"client\""
    );
    assert_eq!(
        std::fs::read_to_string(target.join("options.txt")).unwrap(),
        "fov:90\n"
    );
}

#[test]
fn parses_curseforge_and_multimc_with_top_level_wrapper() {
    let dir = TempDir::new().unwrap();
    let cf = dir.path().join("cf.zip");
    let manifest = serde_json::json!({
        "minecraft": {
            "version": "1.21.1",
            "modLoaders": [{ "id": "neoforge-21.1.73", "primary": true }]
        },
        "name": "Forgecraft",
        "version": "2.0",
        "author": "Rubidium",
        "overrides": "overrides",
        "files": [{ "projectID": 123, "fileID": 456 }]
    });
    write_zip(
        &cf,
        &[
            ("Wrapper/manifest.json", manifest.to_string().as_bytes()),
            ("Wrapper/overrides/mods/local.jar", b"jarbytes"),
        ],
    );
    let parsed = parse_modpack_archive(&cf).unwrap();
    assert_eq!(parsed.preview.format, ModpackFormat::Curseforge);
    assert_eq!(parsed.preview.loader, LoaderKind::NeoForge);
    assert_eq!(parsed.preview.loader_version, "21.1.73");
    assert_eq!(parsed.preview.override_file_count, 1);
    assert_eq!(parsed.preview.skipped_curseforge_files, 1);

    let mmc = dir.path().join("mmc.zip");
    let mmc_json = serde_json::json!({
        "components": [
            { "uid": "net.minecraft", "version": "1.20.1" },
            { "uid": "net.minecraftforge", "version": "47.3.0" }
        ]
    });
    write_zip(
        &mmc,
        &[
            ("mmc-pack.json", mmc_json.to_string().as_bytes()),
            ("instance.cfg", b"name=My Prism Pack\n"),
            (".minecraft/config/a.txt", b"ok"),
        ],
    );
    let parsed_mmc = parse_modpack_archive(&mmc).unwrap();
    assert_eq!(parsed_mmc.preview.format, ModpackFormat::Multimc);
    assert_eq!(parsed_mmc.preview.name, "My Prism Pack");
    assert_eq!(parsed_mmc.preview.loader, LoaderKind::Forge);
    assert_eq!(parsed_mmc.preview.loader_version, "47.3.0");
    assert_eq!(parsed_mmc.preview.override_file_count, 1);
}

#[test]
fn rejects_zip_slip_and_protected_dmc_paths() {
    for bad in [
        "../outside.jar",
        "/etc/passwd",
        "mods/../../escape.jar",
        ".dmc/pending_op.json",
        "instance.toml",
        "C:/Windows/evil.dll",
    ] {
        let err = validate_pack_rel_path(bad).unwrap_err();
        assert_eq!(err.code, ErrorCode::SandboxViolation, "path: {bad}");
    }
}
