//! NeoForge 安装器 `version.json` 解析、镜像还原与本地缓存回归测试。

use std::io::{Cursor, Write};
use std::path::PathBuf;

use zip::{write::SimpleFileOptions, ZipWriter};

use super::*;

#[test]
fn neoforge_profile_and_installer_zip_emit_official_maven_urls() {
    let req = LoaderInstallRequest {
        mc_version: "1.21.1".into(),
        loader_version: "21.1.90".into(),
        pool_dir: PathBuf::from("pool"),
        java_path: None,
    };
    let json = br#"{
        "mainClass":"cpw.mods.bootstraplauncher.BootstrapLauncher",
        "arguments":{"jvm":["-DlibraryDirectory=${library_directory}"],"game":["--launchTarget","forgeclient"]},
        "libraries":[
            {"name":"cpw.mods:bootstraplauncher:2.0.2","downloads":{"artifact":{"url":"https://bmclapi2.bangbang93.com/maven/cpw/mods/bootstraplauncher/2.0.2/bootstraplauncher-2.0.2.jar","sha1":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","size":123}}},
            {"name":"net.neoforged:neoforge:21.1.90:client","downloads":{"artifact":{"url":""}}}
        ]
    }"#;
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    zip.start_file("version.json", SimpleFileOptions::default())
        .unwrap();
    zip.write_all(json).unwrap();
    let jar = zip.finish().unwrap().into_inner();
    let extracted = read_installer_profile(&jar).unwrap();
    let patch = parse_profile_for(
        LoaderKind::NeoForge,
        NEOFORGE_MAVEN_BASE_URL,
        &req,
        &extracted,
    )
    .unwrap();
    assert_eq!(patch.loader, LoaderKind::NeoForge);
    assert_eq!(
        patch.main_class,
        "cpw.mods.bootstraplauncher.BootstrapLauncher"
    );
    assert_eq!(patch.libraries.len(), 2);
    assert_eq!(
        patch.libraries[0].url.as_deref(),
        Some(
            format!(
                "{NEOFORGE_MAVEN_BASE_URL}/cpw/mods/bootstraplauncher/2.0.2/bootstraplauncher-2.0.2.jar"
            )
            .as_str()
        )
    );
    // 空 URL 制品由处理器本地生成，不应伪造 404 下载地址。
    assert_eq!(patch.libraries[1].url, None);
}
