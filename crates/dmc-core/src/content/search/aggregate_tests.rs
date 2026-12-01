//! 离线验证市场聚合的可达窗口与旧缓存在响应新增字段后的可读性。

use crate::content::search::ContentSearchOutcome;
use serde_json::json;

#[test]
fn reachable_total_tracks_the_cursor_that_serves_later_pages() {
    use super::merge::reachable_total;

    assert_eq!(reachable_total(50_000, true, 20), 2_000);
    assert_eq!(reachable_total(50_000, false, 20), 50_000);
    assert_eq!(reachable_total(37, true, 20), 37);
    // 主来源只有 3 项，BBSMC 把首页补到了 20 项，但其余社区命中无法翻页加载。
    assert_eq!(reachable_total(3, true, 20), 20);
}

#[test]
fn old_search_page_without_reachable_total_still_decodes() {
    let old_page = json!({"hits": [], "local_hits": [], "offline": false, "total_hits": 3000});
    let decoded: ContentSearchOutcome = serde_json::from_value(old_page).unwrap();
    assert_eq!(decoded.reachable_total, None);
    assert!(serde_json::to_value(decoded)
        .unwrap()
        .get("reachable_total")
        .is_none());
}

#[tokio::test]
async fn single_source_count_requests_probe_metadata_even_beyond_the_last_page() {
    use super::{
        search_content_aggregated_with_bbsmc, ContentSearchRequest, CurseForgeClient,
        ModrinthClient,
    };
    use crate::{storage::AppDb, ErrorCode};
    use tokio_util::sync::CancellationToken;

    // 无法解析的根地址使客户端在构造请求时返回 InvalidParams，无需套接字。
    // 如果错误地把 limit=0 或超界 offset 直接交给客户端，此处会提前得到成功的“零命中”。
    let temp = tempfile::tempdir().unwrap();
    let db = AppDb::open(temp.path().join("market.db")).unwrap();
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let mr = ModrinthClient::with_base_url(http.clone(), "invalid");
    let cf = CurseForgeClient::with_base_url_anonymous(http, "invalid");
    for source in ["modrinth", "bbsmc", "curseforge"] {
        let req = ContentSearchRequest {
            source: Some(source.into()),
            offset: usize::MAX,
            limit: 0,
            ..Default::default()
        };
        let error = search_content_aggregated_with_bbsmc(
            &db,
            &mr,
            Some(&cf),
            Some(&mr),
            &req,
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidParams, "{source}");
    }
}

#[test]
fn bbsmc_first_and_second_pages_preserve_ranked_prefix_and_all_primary_items() {
    use super::prefix::CommunityPrefix;
    let hit =
        |id: String| serde_json::from_value(json!({"project_id":id,"title":"整合包"})).unwrap();
    let prefix = CommunityPrefix {
        hits: (0..8).map(|i| hit(format!("bbsmc:{i}"))).collect(),
        total: 100,
    };
    let page = |offset, limit| {
        let (mut page, consumed) = prefix.window(offset, limit);
        page.extend(
            (consumed..)
                .take(limit - page.len())
                .map(|i| hit(format!("mr:{i}"))),
        );
        page.into_iter().map(|h| h.project_id).collect::<Vec<_>>()
    };
    let first = page(0, 10);
    assert_eq!(
        &first[..8],
        (0..8).map(|i| format!("bbsmc:{i}")).collect::<Vec<_>>()
    );
    assert_eq!(&first[8..], ["mr:0", "mr:1"]);
    assert_eq!(
        page(10, 10),
        (2..12).map(|i| format!("mr:{i}")).collect::<Vec<_>>()
    );
    assert_eq!(page(6, 4), ["bbsmc:6", "bbsmc:7", "mr:0", "mr:1"]);
}
