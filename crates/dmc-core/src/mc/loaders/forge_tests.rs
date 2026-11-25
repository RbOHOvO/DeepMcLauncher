//! Forge 官方与镜像版本清单端点的回归测试。

use super::*;

#[test]
fn forge_promotions_follow_selected_maven_source() {
    let official = ForgeLoader::with_base_url(reqwest::Client::new(), FORGE_MAVEN_BASE_URL);
    let mirror = ForgeLoader::with_base_url(
        reqwest::Client::new(),
        "https://bmclapi2.bangbang93.com/maven",
    );
    assert_eq!(official.promotions_url, FORGE_PROMOTIONS_URL);
    assert_eq!(
        mirror.promotions_url,
        "https://bmclapi2.bangbang93.com/maven/net/minecraftforge/forge/promotions_slim.json",
    );
}

#[tokio::test]
async fn blocking_forge_installer_matches_direct_profile_and_honors_cancel() {
    use std::io::{Cursor, Write};
    use zip::{write::SimpleFileOptions, ZipWriter};

    let req = LoaderInstallRequest {
        mc_version: "1.20.1".into(),
        loader_version: "47.0.10".into(),
        pool_dir: "pool".into(),
        java_path: None,
    };
    let json = br#"{"mainClass":"Main","libraries":[{"name":"test:lib:1"}]}"#;
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    zip.start_file("version.json", SimpleFileOptions::default())
        .unwrap();
    zip.write_all(json).unwrap();
    let jar = zip.finish().unwrap().into_inner();
    let cancel = CancellationToken::new();
    let expected = parse_profile(&req, json).unwrap();
    assert_eq!(
        Metadata::Installer(jar).parse(&req, &cancel).await.unwrap(),
        expected
    );
    assert_eq!(
        Metadata::Profile(json.to_vec())
            .parse(&req, &cancel)
            .await
            .unwrap(),
        expected
    );
    assert_eq!(
        Metadata::Installer(vec![])
            .parse(&req, &cancel)
            .await
            .unwrap_err()
            .code,
        crate::ErrorCode::InvalidParams
    );
    cancel.cancel();
    assert_eq!(
        Metadata::Installer(vec![])
            .parse(&req, &cancel)
            .await
            .unwrap_err()
            .code,
        crate::ErrorCode::Cancelled
    );
}
