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
