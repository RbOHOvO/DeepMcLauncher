//! 验证搜索候选筛选、日记校验、首条命中和最后一条玩家预览。

use super::*;

#[test]
fn strip_markdown_noise_cleans_bullets_bold_and_backticks() {
    let raw = "- **Java**：已匹配 `Java 21`（满足 MC `1.21.4`）。\n## 总结\n> 一切正常";
    assert_eq!(
        strip_markdown_noise(raw),
        "Java：已匹配 Java 21（满足 MC 1.21.4）。 总结 一切正常"
    );
}

#[test]
fn search_matches_decoded_fields_and_valid_records_only() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.jsonl");
    let diary = r#"{"text":"needle","type":"assistant_text","created_at":1}
{"type":"user_input","text":"needle","turn_id":"bad","created_at":1,"unknown":true}
{"text":"前缀 **N\u0045edle**","turn_id":"first","created_at":1,"type":"assistant_text"}
{"type":"tool_call","tool_name":"unrelated","arguments":{"match":"needle"},"turn_id":"2","call_id":"c","call_index":0,"created_at":1}
{"type":"tool_call","tool_name":"NEEDLE","arguments":{},"turn_id":"2","call_id":"d","call_index":1,"created_at":1}
{"type":"turn_error","message":"Needle","code":"x","turn_id":"3","created_at":1}
{"type":"user_input","text":"- 我的 İSTANBUL","turn_id":"4","created_at":1}
{"type":"user_input","text":" ","turn_id":"5","created_at":1}
{"type":"user_input","text":"invalid preview","created_at":1}"#;
    fs::write(&path, diary.replace('\n', "\r\n")).unwrap();
    let hit = scan_session_file(&path, "needle").unwrap();
    assert_eq!(hit.match_count, 3);
    assert_eq!(hit.matched_turn_id, "first");
    assert_eq!(hit.matched_role, "assistant");
    assert_eq!(hit.snippet, "前缀 NEedle");
    assert_eq!(hit.last_user_preview.as_deref(), Some("我的 İSTANBUL"));
    assert_eq!(
        scan_session_file(&path, "i\u{307}stanbul")
            .unwrap()
            .matched_role,
        "user"
    );
}
