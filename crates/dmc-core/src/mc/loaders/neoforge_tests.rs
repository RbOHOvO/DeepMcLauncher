//! NeoForge 元数据经镜像获取时的官方制品地址回归测试。

use super::*;

#[test]
fn neoforge_profile_and_fallback_emit_official_maven_urls() {
    let req = LoaderInstallRequest {
        mc_version: "1.21.1".into(),
        loader_version: "21.1.90".into(),
        pool_dir: PathBuf::from("pool"),
        java_path: None,
    };
    let json = r#"{"mainClass":"Test","libraries":[
        {"name":"net.neoforged:neoforge:21.1.90:installer"},
        {"name":"net.neoforged:neoforge:21.1.90:installer","url":"https://bmclapi2.bangbang93.com/maven"}
    ]}"#;
    let profile = build_profile(&req, Some(serde_json::from_str(json).unwrap())).unwrap();
    let fallback = build_profile(&req, None).unwrap();
    let expected = format!(
        "{NEOFORGE_MAVEN_BASE_URL}/net/neoforged/neoforge/21.1.90/neoforge-21.1.90-installer.jar"
    );
    for lib in profile.libraries.iter().chain(&fallback.libraries) {
        assert_eq!(lib.url.as_deref(), Some(expected.as_str()));
    }
}
