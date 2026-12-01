//! Forge 与 Quilt 的离线元数据、版本和补丁测试。

use std::io::{Cursor, Write};

use zip::{write::SimpleFileOptions, ZipWriter};

use super::*;
use crate::error::ErrorCode;
use crate::traits::ModLoader;
use crate::types::{LoaderInstallRequest, LoaderKind};

fn request(mc_version: &str, loader_version: &str) -> LoaderInstallRequest {
    LoaderInstallRequest {
        mc_version: mc_version.to_owned(),
        loader_version: loader_version.to_owned(),
        pool_dir: "pool".into(),
        java_path: None,
    }
}

#[test]
fn forge_promotions_sort_numerically_and_preserve_recommended_on_duplicates() {
    let json = r#"{"promos":{
        "1.20.1-recommended":"47.0.9","1.20.1-latest":"1.20.1-47.0.10",
        "1.20.2-latest":"48.0.0","1.12.2-recommended":"14.23.5.2859",
        "1.12.2-latest":"1.12.2-14.23.5.2859"}}"#;
    let versions = parse_forge_promotions_versions("1.20.1", json).unwrap();
    assert_eq!(
        (&*versions[0].version, versions[0].stable),
        ("47.0.10", false)
    );
    assert_eq!(
        (&*versions[1].version, versions[1].stable),
        ("47.0.9", true)
    );
    let duplicate = parse_forge_promotions_versions("1.12.2", json).unwrap();
    assert_eq!(duplicate.len(), 1);
    assert!(duplicate[0].stable);
    assert!(parse_forge_promotions_versions("26.1", json)
        .unwrap()
        .is_empty());
    assert!(parse_forge_promotions_versions("1.20.1", r#"{"promos":[]}"#).is_err());
}

#[test]
fn forge_uses_exact_minecraft_prefixes() {
    assert!(forge_matches_mc_version("1.12.2", "1.12.2-14.23.5.2859"));
    assert!(forge_matches_mc_version("26.1", "26.1-62.0.3"));
    assert!(!forge_matches_mc_version("1.20", "1.20.1-47.0.10"));
    assert!(!forge_matches_mc_version("1.20.1", "1.20.1-../private"));
    assert!(!forge_matches_mc_version("1.20.1", "47.0.10"));
}

#[test]
fn forge_standard_profile_maps_coordinates_and_download_metadata() {
    let patch = forge::parse_profile(&request("1.20.1", "47.0.10"), br#"{
        "mainClass":"cpw.mods.bootstraplauncher.BootstrapLauncher",
        "arguments":{"game":["--launchTarget","forgeclient"],"jvm":["-Dprofile=forge",{"rules":[{"action":"allow"}],"value":["-Dconditional=true"]}]},
        "libraries":[
            {"name":"net.minecraftforge:forge:1.20.1-47.0.10:universal","sha1":"abc","size":9},
            {"name":"x.y:extra:1.0","downloads":{"artifact":{"url":"https://example.test/extra.jar","size":12}}}
        ]}"#).unwrap();
    assert_eq!(patch.loader, LoaderKind::Forge);
    assert_eq!(
        patch.extra_jvm_args,
        ["-Dprofile=forge", "-Dconditional=true"]
    );
    assert_eq!(patch.extra_game_args, ["--launchTarget", "forgeclient"]);
    let rel = "net/minecraftforge/forge/1.20.1-47.0.10/forge-1.20.1-47.0.10-universal.jar";
    assert_eq!(
        patch.libraries[0].path,
        std::path::Path::new("pool/libraries").join(rel)
    );
    assert_eq!(
        patch.libraries[0].url.as_deref(),
        Some(format!("{FORGE_MAVEN_BASE_URL}/{rel}").as_str())
    );
    assert_eq!(patch.libraries[0].sha1.as_deref(), Some("abc"));
    assert_eq!(
        patch.libraries[1].url.as_deref(),
        Some("https://example.test/extra.jar")
    );
    assert_eq!(patch.libraries[1].size, Some(12));
}

#[test]
fn forge_legacy_profile_unwraps_version_info_and_filters_inherited_args() {
    let json = br#"{"versionInfo":{"mainClass":"net.minecraft.launchwrapper.Launch",
        "minecraftArguments":"--username ${auth_player_name} --accessToken ${auth_access_token} --tweakClass net.minecraftforge.FMLTweaker --versionType Forge",
        "libraries":[{"name":"net.minecraftforge:forge:1.12.2-14.23.5.2859"},
        {"name":"example:server-only:1","clientreq":false}]}}"#;
    let mut jar = ZipWriter::new(Cursor::new(Vec::new()));
    jar.start_file("install_profile.json", SimpleFileOptions::default())
        .unwrap();
    jar.write_all(json).unwrap();
    let file = jar.finish().unwrap().into_inner();
    let profile = forge::read_installer_profile(&file).unwrap();
    let patch = forge::parse_profile(&request("1.12.2", "14.23.5.2859"), &profile).unwrap();
    assert_eq!(patch.main_class, "net.minecraft.launchwrapper.Launch");
    assert_eq!(
        patch.extra_game_args,
        ["--tweakClass", "net.minecraftforge.FMLTweaker"]
    );
    assert_eq!(patch.libraries.len(), 1);
    assert!(patch.libraries[0]
        .path
        .ends_with("forge-1.12.2-14.23.5.2859-universal.jar"));
    assert!(forge::read_installer_profile(b"bad zip").is_err());
}

#[test]
fn quilt_metadata_accepts_build_separators_and_marks_prereleases() {
    let versions = quilt::parse_versions(
        "1.20.1",
        r#"[
        {"loader":{"version":"0.26.0+build.132","separator":"+build."}},
        {"loader":{"version":"0.27.0-beta.1"}}, {"loader":{"version":"0.27.0-ALPHA.2"}}
    ]"#,
    )
    .unwrap();
    assert_eq!(versions[0].version, "0.26.0+build.132");
    assert_eq!(versions[0].mc_version, "1.20.1");
    assert_eq!(
        versions
            .iter()
            .map(|version| version.stable)
            .collect::<Vec<_>>(),
        [true, false, false]
    );
    assert!(quilt::parse_versions("1.20.1", r#"[{"loader":{"version":"../bad"}}]"#).is_err());
}

#[test]
fn quilt_profile_recommends_qsl_and_maps_default_and_override_repositories() {
    let patch = quilt::parse_profile(
        &request("1.20.1", "0.26.0"),
        r#"{
        "mainClass":"org.quiltmc.loader.impl.launch.knot.KnotClient",
        "arguments":{"game":["--sample"]},
        "libraries":[{"name":"org.quiltmc:quilt-loader:0.26.0"},
        {"name":"x.y:test:1:client@zip","url":"https://example.test/repo/","sha1":"def","size":10}]}
    "#,
    )
    .unwrap();
    assert_eq!(patch.loader, LoaderKind::Quilt);
    assert_eq!(patch.recommended_companion_mods, ["qsl"]);
    assert_eq!(patch.extra_game_args, ["--sample"]);
    let rel = "org/quiltmc/quilt-loader/0.26.0/quilt-loader-0.26.0.jar";
    assert_eq!(
        patch.libraries[0].path,
        std::path::Path::new("pool/libraries").join(rel)
    );
    assert_eq!(
        patch.libraries[0].url.as_deref(),
        Some(format!("{QUILT_MAVEN_BASE_URL}/{rel}").as_str())
    );
    assert_eq!(
        patch.libraries[1].url.as_deref(),
        Some("https://example.test/repo/x/y/test/1/test-1-client.zip")
    );
}

#[test]
fn malformed_library_errors_do_not_echo_credentials() {
    let req = request("1.20.1", "47.0.10");
    for json in [
        r#"{"mainClass":"Main","libraries":[{"name":"g:../opaque-secret:1"}]}"#,
        r#"{"mainClass":"Main","libraries":[{"name":"g:l:1","url":"https://user:opaque-secret@example.test"}]}"#,
    ] {
        for err in [
            forge::parse_profile(&req, json.as_bytes()).unwrap_err(),
            quilt::parse_profile(&req, json).unwrap_err(),
        ] {
            assert_eq!(err.code, ErrorCode::InvalidParams);
            assert!(!err.message.contains("opaque-secret"));
        }
    }
}

#[tokio::test]
async fn loaders_cancel_before_network_and_reject_invalid_version_paths() {
    let cancel = CancellationToken::new();
    cancel.cancel();
    let client = reqwest::Client::new();
    let fake = "https://user:opaque-secret@example.invalid";
    let forge = ForgeLoader::with_base_url(client.clone(), fake).with_promotions_url(fake);
    let quilt = QuiltLoader::with_base_url(client, fake);
    assert_eq!(forge.kind(), LoaderKind::Forge);
    assert_eq!(quilt.kind(), LoaderKind::Quilt);
    let err = forge
        .list_versions("1.20.1", cancel.clone())
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::Cancelled);
    assert!(!err.message.contains("opaque-secret"));
    let err = quilt
        .install_profile(&request("1.20.1", "0.26.0"), cancel.clone())
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::Cancelled);
    assert!(!err.message.contains("opaque-secret"));
    assert_eq!(
        quilt
            .list_versions("../escape", cancel.clone())
            .await
            .unwrap_err()
            .code,
        ErrorCode::InvalidParams
    );
    assert_eq!(
        forge
            .install_profile(&request("1.20.1", "1.20.2-48.0.0"), cancel)
            .await
            .unwrap_err()
            .code,
        ErrorCode::InvalidParams
    );
}

#[test]
fn forge_accepts_classic_mc_suffixed_versions_and_rejects_cross_mc_prefixes() {
    let json = r#"{"promos":{
        "1.7.10-recommended":"10.13.4.1614-1.7.10",
        "1.7.10-latest":"10.13.4.1614-1.7.10",
        "1.8.9-recommended":"11.15.1.2318-1.8.9"
    }}"#;
    let v17 = parse_forge_promotions_versions("1.7.10", json).unwrap();
    assert_eq!(v17.len(), 1);
    assert_eq!(v17[0].version, "10.13.4.1614-1.7.10");
    assert!(v17[0].stable);

    let v18 = parse_forge_promotions_versions("1.8.9", json).unwrap();
    assert_eq!(v18.len(), 1);
    assert_eq!(v18[0].version, "11.15.1.2318-1.8.9");

    assert!(forge_matches_mc_version(
        "1.7.10",
        "1.7.10-10.13.4.1614-1.7.10"
    ));
    let cross_mc = r#"{"promos":{"1.20.1-latest":"1.20.2-48.0.0"}}"#;
    assert_eq!(
        parse_forge_promotions_versions("1.20.1", cross_mc)
            .unwrap_err()
            .code,
        ErrorCode::InvalidParams
    );
}

#[tokio::test]
async fn forge_install_profile_falls_back_to_mc_suffixed_maven_directory() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let profile_body = r#"{"mainClass":"net.minecraft.launchwrapper.Launch","libraries":[]}"#;
    let server = tokio::spawn(async move {
        for _ in 0..6 {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = [0_u8; 2048];
            let n = sock.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..n]);
            let matched =
                req.contains("/net/minecraftforge/forge/1.7.10-10.13.4.1614-1.7.10/profile.json");
            let resp = if matched {
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{profile_body}",
                    profile_body.len()
                )
            } else {
                "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    .to_owned()
            };
            sock.write_all(resp.as_bytes()).await.unwrap();
            if matched {
                return;
            }
        }
        panic!("expected fallback profile.json request was not received");
    });

    let loader = ForgeLoader::with_base_url(reqwest::Client::new(), format!("http://{addr}"));
    let patch = loader
        .install_profile(&request("1.7.10", "10.13.4.1614"), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(patch.main_class, "net.minecraft.launchwrapper.Launch");
    server.await.unwrap();
}

#[test]
fn forge_mirrored_profile_emits_official_maven_urls() {
    let req = request("1.20.1", "47.0.10");
    let json = br#"{"mainClass":"Test","libraries":[
        {"name":"net.minecraftforge:forge:1.20.1-47.0.10:universal"},
        {"name":"net.minecraftforge:forge:1.20.1-47.0.10:universal",
          "downloads":{"artifact":{"url":"https://bmclapi2.bangbang93.com/maven/forge.jar"}}}
    ]}"#;
    let profile = forge::parse_profile(&req, json).unwrap();
    let expected = format!("{FORGE_MAVEN_BASE_URL}/net/minecraftforge/forge/1.20.1-47.0.10/forge-1.20.1-47.0.10-universal.jar");
    for lib in profile.libraries {
        assert_eq!(lib.url.as_deref(), Some(expected.as_str()));
    }
}
