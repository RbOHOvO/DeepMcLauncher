//! 验证 DSH 实用增强：联网搜索解析与 SSRF 拦截、长期记忆与版本笔记、多模态图片附件回放、分叉零点安全与跨会话全文检索。

use std::sync::Arc;

use base64::Engine;
use dmc_core::storage::FsPaths;
use dmc_core::{AppCore, CallRequest, ErrorCode};
use serde_json::json;
use tokio_util::sync::CancellationToken;

use crate::desktop_bridge::DesktopBridge;
use crate::diary::{DiaryEvent, SessionScope};
use crate::llm::{ChatTurn, LlmClient};
use crate::prompt::{HostSummary, Prompt, ReasoningEffort};
use crate::scheduler::web_tools::{
    html_to_readable_text, parse_bing_html, parse_ddg_html, validate_public_web_url,
};
use crate::tools::FrozenTools;

const TINY_PNG_BYTES: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53,
    0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08, 0xD7, 0x63, 0xF8, 0xCF, 0xC0, 0x00,
    0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D, 0xB0, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E,
    0x44, 0xAE, 0x42, 0x60, 0x82,
];

#[test]
fn web_tools_block_ssrf_and_parse_search_html() {
    for blocked in [
        "http://localhost:8080/secret",
        "http://127.0.0.1/api",
        "http://10.0.0.5/internal",
        "http://172.16.0.1/admin",
        "http://192.168.1.1/router",
        "http://169.254.169.254/latest/meta-data",
        "http://100.64.0.1/cgnat",
        "http://[::1]:3000/",
        "http://[fe80::1]/",
        "http://[fc00::1]/",
        "http://foo.local/bar",
        "http://metadata.google.internal/",
        "file:///etc/passwd",
        "https://user:pass@example.com/path",
    ] {
        assert!(
            validate_public_web_url(blocked).is_err(),
            "SSRF URL must be blocked: {blocked}"
        );
    }
    assert!(validate_public_web_url("https://github.com/SodiumMC/sodium/issues/1").is_ok());

    let target = "https://github.com/SodiumMC/sodium";
    let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(target);
    let bing_html = format!(
        r#"<ol><li class="b_algo"><h2><a href="https://www.bing.com/ck/a?u=a1{b64}&amp;ntb=1">Sodium &amp; Iris</a></h2><p>Fast <b>renderer</b> for MC.</p></li></ol>"#
    );
    let hits = parse_bing_html(&bing_html, 5);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].title, "Sodium & Iris");
    assert_eq!(hits[0].url, target);
    assert_eq!(hits[0].snippet, "Fast renderer for MC.");

    let ddg_html = r#"<a class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fmodrinth.com%2Fmod%2Fsodium">Sodium Mod</a><a class="result__snippet">Modern rendering engine</a>"#;
    let ddg_hits = parse_ddg_html(ddg_html, 5);
    assert_eq!(ddg_hits.len(), 1);
    assert_eq!(ddg_hits[0].url, "https://modrinth.com/mod/sodium");
    assert_eq!(ddg_hits[0].snippet, "Modern rendering engine");

    let text = html_to_readable_text(
        "<html><head><style>body{color:red}</style><script>alert(1)</script></head><body><h1>Crash Fix</h1><p>Disable <code>badmod</code> &amp; restart.</p></body></html>",
    );
    assert!(text.contains("Crash Fix"));
    assert!(text.contains("Disable badmod & restart."));
    assert!(!text.contains("alert(1)"));
    assert!(!text.contains("color:red"));
}

#[tokio::test]
async fn memory_store_and_desktop_ops_inject_into_layer2_with_redaction() {
    let dir = tempfile::tempdir().unwrap();
    let core = Arc::new(
        AppCore::open(FsPaths::from_roots(
            dir.path().join("app"),
            dir.path().join("data"),
        ))
        .unwrap(),
    );
    core.redactor().register("api_key", "sk-secret-memory-999");
    let inst = super::instance("pack_alpha");
    core.create_instance(&inst).await.unwrap();
    let bridge = DesktopBridge::new(Arc::clone(&core));

    let save_global = bridge
        .invoke_desktop(
            CallRequest {
                command: "ai.memory_set".into(),
                params: json!({
                    "scope": "global",
                    "content": "- 偏好 Fabric 1.21.1 + Sodium\n- 泄露 sk-secret-memory-999"
                }),
                confirm_token: None,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(save_global["saved"], true);

    let save_inst = bridge
        .invoke_desktop(
            CallRequest {
                command: "ai.memory_set".into(),
                params: json!({
                    "scope": "instance",
                    "instance_id": "pack_alpha",
                    "content": "# 整合包笔记\n不要升级 Sodium"
                }),
                confirm_token: None,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(save_inst["saved"], true);

    let got = bridge
        .invoke_desktop(
            CallRequest {
                command: "ai.memory_get".into(),
                params: json!({ "instance_id": "pack_alpha" }),
                confirm_token: None,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let gm = got["global_memory"].as_str().unwrap();
    assert!(gm.contains("偏好 Fabric 1.21.1"));
    assert!(!gm.contains("sk-secret-memory-999"));
    assert!(gm.contains("<REDACTED:api_key>"));
    assert!(got["instance_notes"]
        .as_str()
        .unwrap()
        .contains("不要升级 Sodium"));

    let opened = bridge
        .workbench()
        .open_or_create_session(
            &SessionScope::Instance {
                instance_id: "pack_alpha".into(),
            },
            "ses_mem_ctx",
        )
        .unwrap();
    let snap = opened
        .events
        .iter()
        .find_map(|e| match e {
            DiaryEvent::SessionContext { snapshot } => Some(snapshot),
            _ => None,
        })
        .unwrap();
    assert!(snap["global_memory"]
        .as_str()
        .unwrap()
        .contains("偏好 Fabric 1.21.1"));
    assert!(snap["project_md"]
        .as_str()
        .unwrap()
        .contains("不要升级 Sodium"));
}

#[tokio::test]
async fn multimodal_images_fork_replay_and_token_budget_and_cross_session_search() {
    let dir = tempfile::tempdir().unwrap();
    let paths = FsPaths::from_roots(dir.path().join("app"), dir.path().join("data"));
    let core = Arc::new(AppCore::open(paths.clone()).unwrap());
    let inst = super::instance("pack_search");
    core.create_instance(&inst).await.unwrap();
    let bridge = DesktopBridge::new(Arc::clone(&core));

    // 1. Validate magic bytes rejection
    let bad_img = crate::desktop_schema::AiImageInput {
        mime_type: "image/png".into(),
        data_base64: base64::engine::general_purpose::STANDARD.encode(b"not a png"),
        file_name: Some("fake.png".into()),
        width: None,
        height: None,
    };
    assert_eq!(
        crate::image_store::save_session_images(&paths, "ses_img_1", &[bad_img])
            .unwrap_err()
            .code,
        ErrorCode::InvalidParams
    );

    // 2. Save valid PNG, append to session, replay as OpenAI image_url, verify token budget stays bounded
    let png_b64 = base64::engine::general_purpose::STANDARD.encode(TINY_PNG_BYTES);
    let good_img = crate::desktop_schema::AiImageInput {
        mime_type: "image/png".into(),
        data_base64: png_b64,
        file_name: Some("shader_bug.png".into()),
        width: Some(1),
        height: Some(1),
    };
    let mut sess = bridge
        .workbench()
        .open_or_create_session(&SessionScope::Global, "ses_img_1")
        .unwrap();
    let refs = crate::image_store::save_session_images(&paths, "ses_img_1", &[good_img]).unwrap();
    assert_eq!(refs.len(), 1);
    sess.diary
        .append(&DiaryEvent::UserInput {
            turn_id: "t_img".into(),
            text: "看看这个光影黑屏截图".into(),
            attached_run_id: None,
            mode: None,
            images: refs.clone(),
            created_at: 100,
        })
        .unwrap();
    sess.diary
        .append(&DiaryEvent::AssistantText {
            finish_reason: None,
            turn_id: "t_img".into(),
            text: "这是 Iris 与 Sodium 版本不匹配导致的渲染黑屏。".into(),
            usage: None,
            created_at: 101,
        })
        .unwrap();
    sess.refresh_events().unwrap();

    // Replay into ChatRequest with image paths attached
    let prompt = Prompt::new(
        FrozenTools::build_default(),
        &HostSummary {
            os: "macOS".into(),
            chip: "arm64".into(),
            memory_mib: 16384,
        },
        None,
        None,
        core.redactor(),
    )
    .unwrap();
    let client = LlmClient::new((**core.redactor()).clone(), core.events().clone())
        .unwrap()
        .with_paths(Some(paths.clone()));
    let prof = super::profile(dmc_core::ReasoningReplayPolicy::Omit);
    let step = client
        .prepare_step_with_effort(
            &prof,
            None,
            &prompt,
            &ChatTurn {
                session_id: "ses_img_1",
                turn_id: "t_img",
                diary_events: &sess.events,
                goal_progress: Some("继续排查"),
            },
            false,
            ReasoningEffort::Auto,
        )
        .unwrap();
    assert!(step.input_tokens() < 20_000);
    let parsed_body: serde_json::Value = serde_json::from_str(step.encoded()).unwrap();
    let user_msg = parsed_body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "user")
        .unwrap();
    let parts = user_msg["content"].as_array().unwrap();
    assert_eq!(parts[0]["type"], "text");
    assert_eq!(parts[1]["type"], "image_url");
    assert!(parts[1]["image_url"]["url"]
        .as_str()
        .unwrap()
        .starts_with("data:image/png;base64,"));
    drop(sess);

    // 3. ai.read_image reads image back for UI preview
    let img_resp = bridge
        .invoke_desktop(
            CallRequest {
                command: "ai.read_image".into(),
                params: json!({
                    "session_id": "ses_img_1",
                    "attachment_id": refs[0].attachment_id,
                }),
                confirm_token: None,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(img_resp["mime_type"], "image/png");
    assert!(img_resp["data_url"]
        .as_str()
        .unwrap()
        .starts_with("data:image/png;base64,"));

    // 4. Fork copies images AND from_seq == 0 never panics
    let forked = bridge
        .invoke_desktop(
            CallRequest {
                command: "ai.session_fork".into(),
                params: json!({
                    "scope": { "kind": "global" },
                    "source_session_id": "ses_img_1",
                    "from_seq": 2,
                    "new_session_id": "ses_img_fork"
                }),
                confirm_token: None,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(forked["session_id"], "ses_img_fork");
    let forked_img = bridge
        .invoke_desktop(
            CallRequest {
                command: "ai.read_image".into(),
                params: json!({
                    "session_id": "ses_img_fork",
                    "attachment_id": refs[0].attachment_id,
                }),
                confirm_token: None,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(forked_img["mime_type"], "image/png");

    let zero_fork = bridge
        .invoke_desktop(
            CallRequest {
                command: "ai.session_fork".into(),
                params: json!({
                    "scope": { "kind": "global" },
                    "source_session_id": "ses_img_1",
                    "from_seq": 0,
                    "new_session_id": "ses_zero_fork"
                }),
                confirm_token: None,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(zero_fork["events"].as_array().unwrap().len(), 1);

    // 5. Cross-session search finds matches across Global + Instance scopes
    let mut inst_sess = bridge
        .workbench()
        .open_or_create_session(
            &SessionScope::Instance {
                instance_id: "pack_search".into(),
            },
            "ses_inst_search",
        )
        .unwrap();
    inst_sess
        .diary
        .append(&DiaryEvent::UserInput {
            turn_id: "t_s".into(),
            text: "Iris 光影在 1.21.1 上报错".into(),
            attached_run_id: None,
            mode: None,
            images: Vec::new(),
            created_at: 200,
        })
        .unwrap();
    drop(inst_sess);

    let search = bridge
        .invoke_desktop(
            CallRequest {
                command: "ai.session_search".into(),
                params: json!({ "query": "iris" }),
                confirm_token: None,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let hits = search["hits"].as_array().unwrap();
    assert!(hits.len() >= 2);
    assert!(hits.iter().any(|h| h["session_id"] == "ses_inst_search"));
    assert!(hits.iter().any(|h| h["session_id"] == "ses_img_1"));
}
