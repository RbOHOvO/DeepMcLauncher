//! 启动器全能力 AI 安全门禁回归测试：真实内存探测、Schema 白名单、凭据黑名单、Plan/L2/AutoEdit/L3 分级与钩子确认协同。

mod common;

use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex};

use async_trait::async_trait;
use dmc_ai::cards::{AiCard, FeedbackChannel, FeedbackReply, FeedbackRequest};
use dmc_ai::diary::{DiaryEvent, FeedbackDecision, SessionScope, ToolResultStatus};
use dmc_ai::llm_sse::StreamToolCall;
use dmc_ai::scheduler::{ToolBatch, ToolBatchScheduler};
use dmc_ai::tools::{encode_tool_name, FrozenTools};
use dmc_ai::undo::TurnUndoTracker;
use dmc_ai::HarnessMode;
use dmc_core::{DmcResult, ErrorCode, L3ApprovalHandler, L3ApprovalRequest, L3Decision};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use common::Fixture;

struct RecordingApproveFeedback {
    count: Arc<AtomicUsize>,
    cards: Arc<StdMutex<Vec<(String, String, String)>>>,
}

#[async_trait]
impl FeedbackChannel for RecordingApproveFeedback {
    async fn request_feedback(
        &self,
        req: FeedbackRequest,
        _cancel: CancellationToken,
    ) -> DmcResult<FeedbackReply> {
        self.count.fetch_add(1, Ordering::SeqCst);
        if let AiCard::Approval(card) = req.card {
            self.cards.lock().unwrap().push((
                card.tool_name,
                card.target_summary,
                card.risk_summary,
            ));
        }
        Ok(FeedbackReply::new(FeedbackDecision::Approved))
    }
}

struct CountingL3(Arc<AtomicUsize>, L3Decision);

#[async_trait]
impl L3ApprovalHandler for CountingL3 {
    async fn request_approval(&self, _req: L3ApprovalRequest) -> DmcResult<L3Decision> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(self.1)
    }
}

fn tool_call(cmd: &str, arguments: Value) -> StreamToolCall {
    StreamToolCall {
        index: 0,
        id: format!("call_{}", cmd.replace('.', "_")),
        name: encode_tool_name(cmd),
        arguments,
    }
}

async fn run_one(
    sched: &ToolBatchScheduler,
    diary: &mut dmc_ai::diary::SessionDiary,
    session_id: &str,
    turn_id: &str,
    call: StreamToolCall,
    mode: HarnessMode,
) -> (ToolResultStatus, Value) {
    let mut undo = TurnUndoTracker::new(turn_id);
    let out = sched
        .run_harness_batch(
            ToolBatch {
                session_id,
                turn_id,
                calls: &[call],
            },
            diary,
            &mut undo,
            CancellationToken::new(),
            None,
            mode,
        )
        .await
        .unwrap();
    let DiaryEvent::ToolResult {
        status, content, ..
    } = out.results.into_iter().next().unwrap()
    else {
        panic!("expected ToolResult");
    };
    (status, content)
}

#[tokio::test]
async fn default_session_snapshot_reports_real_host_memory_mib() {
    assert!(dmc_core::host_total_memory_mib() > 0);
    let f = Fixture::new();
    let wb = dmc_ai::AiWorkbench::new(Arc::clone(&f.core));
    let sess = wb
        .open_or_create_session(&SessionScope::Global, "ses_mem")
        .unwrap();
    let snapshot = sess
        .events
        .iter()
        .find_map(|ev| match ev {
            DiaryEvent::SessionContext { snapshot } => Some(snapshot),
            _ => None,
        })
        .expect("session context snapshot");
    assert!(snapshot["host"]["memory_mib"].as_u64().unwrap_or(0) > 0);
}

#[tokio::test]
async fn launcher_schema_and_invoke_enforce_denylist_and_direct_redirects() {
    let f = Fixture::new();
    let wb = dmc_ai::AiWorkbench::new(Arc::clone(&f.core));
    let mut sess = wb
        .open_or_create_session(&SessionScope::Global, "ses_schema")
        .unwrap();
    let sched = ToolBatchScheduler::new(Arc::clone(&f.core), FrozenTools::build_default());

    let (status, list) = run_one(
        &sched,
        &mut sess.diary,
        "ses_schema",
        "t1",
        tool_call("launcher.schema", json!({})),
        HarnessMode::Plan,
    )
    .await;
    assert_eq!(status, ToolResultStatus::Ok);
    let cmds = list["commands"]
        .as_object()
        .expect("full launcher.schema fits inline without externalization");
    assert!(cmds.contains_key("java.match"));
    assert!(cmds.contains_key("saves.backup"));
    assert!(cmds.contains_key("content.search_mcmod"));
    assert!(cmds.contains_key("instance.scan_downloads"));
    assert!(cmds.contains_key("instance.import_url"));
    assert!(cmds.contains_key("system.open_url"));
    assert!(!cmds.contains_key("auth.login_yggdrasil"));
    assert!(!cmds.contains_key("config.set_proxy_credentials"));
    assert!(!cmds.contains_key("content.set_curseforge_api_key"));

    let (status, java_list) = run_one(
        &sched,
        &mut sess.diary,
        "ses_schema",
        "t1_prefix",
        tool_call("launcher.schema", json!({"prefix": "java."})),
        HarnessMode::Plan,
    )
    .await;
    assert_eq!(status, ToolResultStatus::Ok);
    assert!(java_list["commands"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v["command"] == "java.match"));

    // 单个 Schema 查询允许普通命令、拒绝明文凭据命令
    let (status, detail) = run_one(
        &sched,
        &mut sess.diary,
        "ses_schema",
        "t2",
        tool_call("launcher.schema", json!({"command": "java.match"})),
        HarnessMode::Plan,
    )
    .await;
    assert_eq!(status, ToolResultStatus::Ok);
    assert_eq!(detail["command"], "java.match");
    assert!(detail["schema"]["params_schema"].is_object());

    for denied in [
        "auth.login_yggdrasil",
        "config.set_proxy_credentials",
        "content.set_curseforge_api_key",
        "ai.send_message",
        "launcher.invoke",
        "dmc_confirm_l3",
    ] {
        let (st, err) = run_one(
            &sched,
            &mut sess.diary,
            "ses_schema",
            "t_deny",
            tool_call("launcher.invoke", json!({"command": denied, "params": {}})),
            HarnessMode::AutoEdit,
        )
        .await;
        assert_eq!(st, ToolResultStatus::Error, "expected block for {denied}");
        assert_eq!(
            err["error"]["code"],
            ErrorCode::SandboxViolation.as_str(),
            "expected SANDBOX_VIOLATION for {denied}"
        );
    }

    // 禁止通过 launcher.invoke 绕过 CloneDiffCard / CrashRepair / artifact.read 专有工具
    for direct in ["instance.apply_clone", "mc.launch", "artifact.read"] {
        let (st, err) = run_one(
            &sched,
            &mut sess.diary,
            "ses_schema",
            "t_redirect",
            tool_call("launcher.invoke", json!({"command": direct, "params": {}})),
            HarnessMode::AutoEdit,
        )
        .await;
        assert_eq!(st, ToolResultStatus::Error);
        assert_eq!(err["error"]["code"], ErrorCode::InvalidParams.as_str());
    }
}

#[tokio::test]
async fn plan_standard_autoedit_and_l3_gates_protect_all_launcher_capabilities() {
    let f = Fixture::new();
    let seed_root = f.instance("seed_inst").await;
    fs::write(seed_root.join("options.txt"), "fov:70\n").unwrap();
    let wb = dmc_ai::AiWorkbench::new(Arc::clone(&f.core));
    let mut sess = wb
        .open_or_create_session(&SessionScope::Global, "ses_gates")
        .unwrap();

    // 1. Plan 模式放行只读 instance.get 与 launcher.invoke，拦截所有写入与宿主机路径 L3 扫描
    let deny_sched = ToolBatchScheduler::new(Arc::clone(&f.core), FrozenTools::build_default());
    let (st, inst_cfg) = run_one(
        &deny_sched,
        &mut sess.diary,
        "ses_gates",
        "t_plan_get",
        tool_call("instance.get", json!({"instance_id": "seed_inst"})),
        HarnessMode::Plan,
    )
    .await;
    assert_eq!(st, ToolResultStatus::Ok);
    assert_eq!(inst_cfg["id"], "seed_inst");
    let (st, disk) = run_one(
        &deny_sched,
        &mut sess.diary,
        "ses_gates",
        "t_plan_ro",
        tool_call(
            "launcher.invoke",
            json!({"command": "system.disk_space", "params": {}}),
        ),
        HarnessMode::Plan,
    )
    .await;
    assert_eq!(st, ToolResultStatus::Ok);
    assert!(disk.is_object());

    for blocked_in_plan in [
        tool_call(
            "instance.create",
            json!({"id": "plan_v", "name": "Plan", "mc_version": "1.21.1"}),
        ),
        tool_call(
            "launcher.invoke",
            json!({"command": "instance.scan_external_mc", "params": {"mc_dir": "__default__"}}),
        ),
        tool_call(
            "launcher.invoke",
            json!({"command": "mc.export_script", "params": {"instance_id": "x", "output_path": "/tmp/out.sh"}}),
        ),
    ] {
        let (st, err) = run_one(
            &deny_sched,
            &mut sess.diary,
            "ses_gates",
            "t_plan_block",
            blocked_in_plan,
            HarnessMode::Plan,
        )
        .await;
        assert_eq!(st, ToolResultStatus::Error);
        assert_eq!(err["error"]["code"], ErrorCode::SandboxViolation.as_str());
    }

    // 2. Standard 模式下无钩子新建版本、创建快照等不涉数据安全的操作直接自动批准；删改数据/含钩子仍必须弹 L2 确认卡
    let (st, created_std) = run_one(
        &deny_sched,
        &mut sess.diary,
        "ses_gates",
        "t_std_safe_create",
        tool_call(
            "instance.create",
            json!({"id": "std_v", "name": "Std", "mc_version": "1.21.1", "loader": "neoforge", "loader_version": "21.1.90"}),
        ),
        HarnessMode::Default,
    )
    .await;
    assert_eq!(st, ToolResultStatus::Ok);
    assert_eq!(created_std["id"], "std_v");

    let (st, _) = run_one(
        &deny_sched,
        &mut sess.diary,
        "ses_gates",
        "t_std_deny_hooks",
        tool_call(
            "instance.create",
            json!({"id": "std_hooks", "name": "Hooks", "mc_version": "1.21.1", "hooks": {"pre_launch": "echo hi"}}),
        ),
        HarnessMode::Default,
    )
    .await;
    assert_eq!(st, ToolResultStatus::ApprovalDenied);

    let (st, _) = run_one(
        &deny_sched,
        &mut sess.diary,
        "ses_gates",
        "t_std_deny_delete_ws",
        tool_call(
            "launcher.invoke",
            json!({"command": "workspace.delete", "params": {"instance_id": "seed_inst", "rel_path": "options.txt"}}),
        ),
        HarnessMode::Default,
    )
    .await;
    assert_eq!(st, ToolResultStatus::ApprovalDenied);

    // 3. AutoEdit 模式自动放行无钩子的新建版本，但含钩子/全局配置/离线账号仍必须弹 L2 确认卡并展示具体变更内容
    let fb_count = Arc::new(AtomicUsize::new(0));
    let fb_cards = Arc::new(StdMutex::new(Vec::new()));
    let l3_count = Arc::new(AtomicUsize::new(0));
    let approve_sched = ToolBatchScheduler::new(Arc::clone(&f.core), FrozenTools::build_default())
        .with_feedback_channel(Arc::new(RecordingApproveFeedback {
            count: Arc::clone(&fb_count),
            cards: Arc::clone(&fb_cards),
        }))
        .with_l3_approval_handler(Arc::new(CountingL3(
            Arc::clone(&l3_count),
            L3Decision::Approved,
        )));

    let (st, created) = run_one(
        &approve_sched,
        &mut sess.diary,
        "ses_gates",
        "t_auto_create",
        tool_call(
            "instance.create",
            json!({"id": "nf_1211", "name": "NeoForge 1.21.1", "mc_version": "1.21.1", "loader": "neoforge", "loader_version": "21.1.90"}),
        ),
        HarnessMode::AutoEdit,
    )
    .await;
    assert_eq!(st, ToolResultStatus::Ok);
    assert_eq!(created["id"], "nf_1211");
    assert_eq!(fb_count.load(Ordering::SeqCst), 0);

    // 3b. AutoEdit 下修改钩子仍必须弹 L2 确认卡，并通过 confirm_token 协同一次落地
    let (st, updated) = run_one(
        &approve_sched,
        &mut sess.diary,
        "ses_gates",
        "t_auto_hooks",
        tool_call(
            "instance.update",
            json!({"instance_id": "nf_1211", "hooks": {"pre_launch": "echo hi", "post_exit": ""}}),
        ),
        HarnessMode::AutoEdit,
    )
    .await;
    assert_eq!(st, ToolResultStatus::Ok);
    assert_eq!(updated["hooks"]["pre_launch"], "echo hi");
    assert_eq!(fb_count.load(Ordering::SeqCst), 1);
    assert!(fb_cards
        .lock()
        .unwrap()
        .iter()
        .any(|(t, target, _)| t == "instance.update" && target.contains("echo hi")));

    // 3b2. RuntimePatch 局部更新内存绝不清空已有自定义 Java / JVM 参数
    let (st, _) = run_one(
        &approve_sched,
        &mut sess.diary,
        "ses_gates",
        "t_set_jvm",
        tool_call(
            "instance.update",
            json!({"instance_id": "nf_1211", "runtime": {"java_mode": "custom", "java_path": "/usr/bin/java", "extra_jvm_args": ["-XX:+UseZGC"]}}),
        ),
        HarnessMode::AutoEdit,
    )
    .await;
    assert_eq!(st, ToolResultStatus::Ok);
    let (st, mem_only) = run_one(
        &approve_sched,
        &mut sess.diary,
        "ses_gates",
        "t_mem_only",
        tool_call(
            "instance.update",
            json!({"instance_id": "nf_1211", "runtime": {"max_memory_mb": 6144}}),
        ),
        HarnessMode::AutoEdit,
    )
    .await;
    assert_eq!(st, ToolResultStatus::Ok);
    assert_eq!(mem_only["runtime"]["max_memory_mb"], 6144);
    assert_eq!(mem_only["runtime"]["java_path"], "/usr/bin/java");
    assert_eq!(
        mem_only["runtime"]["extra_jvm_args"],
        json!(["-XX:+UseZGC"])
    );

    // 3b3. 冲突版本标识与整合包非法目标被拦截
    let (st, conflict_err) = run_one(
        &approve_sched,
        &mut sess.diary,
        "ses_gates",
        "t_conflict_id",
        tool_call(
            "launcher.invoke",
            json!({"command": "instance.update", "params": {"instance_id": "nf_1211", "id": "other_id"}}),
        ),
        HarnessMode::AutoEdit,
    )
    .await;
    assert_eq!(st, ToolResultStatus::Error);
    assert_eq!(
        conflict_err["error"]["code"],
        ErrorCode::InvalidParams.as_str()
    );
    let (st, mp_err) = run_one(
        &approve_sched,
        &mut sess.diary,
        "ses_gates",
        "t_mp_target",
        tool_call(
            "content.install",
            json!({"content_kind": "modpack", "project_id_or_slug": "GQlpR4Kw", "instance_id": "nf_1211"}),
        ),
        HarnessMode::AutoEdit,
    )
    .await;
    assert_eq!(st, ToolResultStatus::Error);
    assert_eq!(mp_err["error"]["code"], ErrorCode::InvalidParams.as_str());

    // 3c. 被拒绝的黑名单明文凭据调用参数绝不落盘 JSONL 日记
    let (st, _) = run_one(
        &approve_sched,
        &mut sess.diary,
        "ses_gates",
        "t_secret_scrub",
        tool_call(
            "launcher.invoke",
            json!({"command": "auth.login_yggdrasil", "params": {"server_url": "https://example.com", "username": "u", "password": "PlainPasswordNeverInDiary99!"}}),
        ),
        HarnessMode::AutoEdit,
    )
    .await;
    assert_eq!(st, ToolResultStatus::Error);
    let raw_diary = fs::read_to_string(sess.diary.path()).unwrap();
    assert!(!raw_diary.contains("PlainPasswordNeverInDiary99!"));

    // 3d. AutoEdit 下创建离线账号仍必须弹 L2 确认卡
    let before_auth_cards = fb_count.load(Ordering::SeqCst);
    let (st, acct) = run_one(
        &approve_sched,
        &mut sess.diary,
        "ses_gates",
        "t_auto_auth",
        tool_call(
            "launcher.invoke",
            json!({"command": "auth.create_offline", "params": {"username": "Builder"}}),
        ),
        HarnessMode::AutoEdit,
    )
    .await;
    assert_eq!(st, ToolResultStatus::Ok);
    assert_eq!(acct["username"], "Builder");
    assert_eq!(fb_count.load(Ordering::SeqCst), before_auth_cards + 1);

    // 4. 工作区写入正式 saves/ 即使在 AutoEdit 下也直接 SANDBOX_VIOLATION 硬拒
    let root = f.core.instance_dir("nf_1211").unwrap();
    fs::create_dir_all(root.join("saves/world1")).unwrap();
    let (st, err) = run_one(
        &approve_sched,
        &mut sess.diary,
        "ses_gates",
        "t_ws_saves",
        tool_call(
            "launcher.invoke",
            json!({"command": "workspace.write", "params": {"instance_id": "nf_1211", "rel_path": "saves/world1/hack.txt", "text": "no"}}),
        ),
        HarnessMode::AutoEdit,
    )
    .await;
    assert_eq!(st, ToolResultStatus::Error);
    assert_eq!(err["error"]["code"], ErrorCode::SandboxViolation.as_str());

    // 5. L3 极危命令（instance.delete）无桌面处理器时必返 GUI_NOT_CONNECTED，有桌面处理器时强制走 L3 60s 审批（AutoEdit 绝不豁免）
    let (st, err) = run_one(
        &deny_sched,
        &mut sess.diary,
        "ses_gates",
        "t_l3_noconn",
        tool_call(
            "launcher.invoke",
            json!({"command": "instance.delete", "params": {"instance_id": "nf_1211"}}),
        ),
        HarnessMode::AutoEdit,
    )
    .await;
    assert_eq!(st, ToolResultStatus::Error);
    assert_eq!(err["error"]["code"], ErrorCode::GuiNotConnected.as_str());

    let (st, _) = run_one(
        &approve_sched,
        &mut sess.diary,
        "ses_gates",
        "t_l3_approve",
        tool_call(
            "launcher.invoke",
            json!({"command": "instance.delete", "params": {"instance_id": "nf_1211"}}),
        ),
        HarnessMode::AutoEdit,
    )
    .await;
    assert_eq!(st, ToolResultStatus::Ok);
    assert_eq!(l3_count.load(Ordering::SeqCst), 1);
    assert!(f.core.load_instance("nf_1211").is_err());

    // 6. 社区整合包生态指令策略：scan_downloads / search_mcmod 属只读；open_url / import_url 走 L2 并在卡片展示 URL
    let (st, schema_scan) = run_one(
        &deny_sched,
        &mut sess.diary,
        "ses_gates",
        "t_comm_schema_scan",
        tool_call(
            "launcher.schema",
            json!({"command": "instance.scan_downloads"}),
        ),
        HarnessMode::Plan,
    )
    .await;
    assert_eq!(st, ToolResultStatus::Ok);
    assert_eq!(schema_scan["access_mode"], "read_only");
    let (st, schema_mcmod) = run_one(
        &deny_sched,
        &mut sess.diary,
        "ses_gates",
        "t_comm_schema_mcmod",
        tool_call(
            "launcher.schema",
            json!({"command": "content.search_mcmod"}),
        ),
        HarnessMode::Plan,
    )
    .await;
    assert_eq!(st, ToolResultStatus::Ok);
    assert_eq!(schema_mcmod["access_mode"], "read_only");

    // Default 模式下快照删除等破坏性操作仍必须弹 L2 确认卡（无界面时拒批）
    let (st, _) = run_one(
        &deny_sched,
        &mut sess.diary,
        "ses_gates",
        "t_snap_del_deny",
        tool_call(
            "launcher.invoke",
            json!({"command": "snapshot.delete", "params": {"instance_id": "seed_inst", "snapshot_id": "snap_1"}}),
        ),
        HarnessMode::Default,
    )
    .await;
    assert_eq!(st, ToolResultStatus::ApprovalDenied);

    // 非 HTTPS 链接即便通过审批也会被核心硬拒
    let (st, bad_url_err) = run_one(
        &approve_sched,
        &mut sess.diary,
        "ses_gates",
        "t_open_url_bad",
        tool_call(
            "launcher.invoke",
            json!({"command": "system.open_url", "params": {"url": "file:///etc/passwd"}}),
        ),
        HarnessMode::AutoEdit,
    )
    .await;
    assert_eq!(st, ToolResultStatus::Error);
    assert_eq!(
        bad_url_err["error"]["code"],
        ErrorCode::InvalidParams.as_str()
    );

    // 7. mod.list 剥离 Base64 图标保持紧凑；mod.toggle 缺 mods/ 前缀附带明确 hint；log.read(wait_secs) 对已退出进程立刻返回 exit_code
    let inst_root = f.core.instance_dir("seed_inst").unwrap();
    let mods_dir = inst_root.join("mods");
    std::fs::create_dir_all(&mods_dir).unwrap();
    std::fs::write(mods_dir.join("demo_icon_mod.jar"), b"mock-jar-bytes").unwrap();
    let (st, mod_list) = run_one(
        &approve_sched,
        &mut sess.diary,
        "ses_gates",
        "t_mod_list_compact",
        tool_call("mod.list", json!({"instance_id": "seed_inst"})),
        HarnessMode::Default,
    )
    .await;
    assert_eq!(st, ToolResultStatus::Ok);
    let mods = mod_list.as_array().expect("compact mod array");
    assert_eq!(mods.len(), 1);
    assert_eq!(mods[0]["rel_path"], "mods/demo_icon_mod.jar");
    assert_eq!(mods[0]["enabled"], true);
    assert!(mods[0].get("icon_data_url").is_none());
    assert!(mods[0].get("sha256").is_none());
    assert!(mods[0].get("sha512").is_none());

    let (st, bad_toggle) = run_one(
        &approve_sched,
        &mut sess.diary,
        "ses_gates",
        "t_toggle_hint",
        tool_call(
            "mod.toggle",
            json!({"instance_id": "seed_inst", "rel_path": "demo_icon_mod.jar", "enabled": false}),
        ),
        HarnessMode::Default,
    )
    .await;
    assert_eq!(st, ToolResultStatus::Error);
    assert!(bad_toggle["error"]["hint"]
        .as_str()
        .is_some_and(|h| h.contains("mods/")));

    // log.read(wait_secs=5) 对已崩溃进程立刻返回且携带 exit_code
    let log_dir = inst_root.join(".dmc/game_logs");
    std::fs::create_dir_all(&log_dir).unwrap();
    std::fs::write(log_dir.join("run_done_1.log"), "line1\nline2\n").unwrap();
    let db = f.core.db().unwrap();
    db.insert_run_starting("run_done_1", "seed_inst", None)
        .unwrap();
    db.mark_run_exited_with_outcome("run_done_1", Some(134), false)
        .unwrap();
    let started = std::time::Instant::now();
    let (st, log_res) = run_one(
        &approve_sched,
        &mut sess.diary,
        "ses_gates",
        "t_log_wait",
        tool_call(
            "log.read",
            json!({"run_id": "run_done_1", "tail_lines": 10, "wait_secs": 5}),
        ),
        HarnessMode::Default,
    )
    .await;
    assert_eq!(st, ToolResultStatus::Ok);
    assert!(
        started.elapsed() < std::time::Duration::from_secs(2),
        "log.read should return immediately for exited run"
    );
    assert_eq!(log_res["exit_code"], 134);
    assert_eq!(log_res["lines"], json!(["line1", "line2"]));

    // artifact.read 支持 query 关键词过滤
    let art = f
        .core
        .write_redacted_artifact("ses_gates", "foo\nCreateBetterFPS.jar\nbar\n")
        .await
        .unwrap();
    let (st, art_res) = run_one(
        &approve_sched,
        &mut sess.diary,
        "ses_gates",
        "t_art_query",
        tool_call(
            "artifact.read",
            json!({"artifact_id": art.artifact_id, "offset_line": 0, "limit_lines": 20, "query": "betterfps"}),
        ),
        HarnessMode::Default,
    )
    .await;
    assert_eq!(st, ToolResultStatus::Ok);
    assert_eq!(art_res["total_lines"], 1);
    assert_eq!(art_res["lines"], json!(["L1: CreateBetterFPS.jar"]));
}

#[tokio::test]
async fn tool_contract_fixes_cover_hooks_crash_schema_clone_invoke_undo_and_offline_launch() {
    use dmc_core::mc::loaders::record_verified_installer_sha256;
    use dmc_core::mc::SharedPool;
    use dmc_core::{AssetKind, DownloadMirror, GameSpec, InstanceConfig, LoaderKind};
    use sha2::{Digest, Sha256};

    let f = Fixture::new();
    let seed_root = f.instance("seed_inst").await;
    let wb = dmc_ai::AiWorkbench::new(Arc::clone(&f.core));
    let mut sess = wb
        .open_or_create_session(&SessionScope::Global, "ses_contracts")
        .unwrap();
    let deny_sched = ToolBatchScheduler::new(Arc::clone(&f.core), FrozenTools::build_default());

    // 1. Bug 6: instance.create 带显式空 hooks: {} 或空串在 Default 模式下自动放行，非空钩子仍需 L2
    for (id, hooks) in [
        ("empty_hooks_obj", json!({})),
        (
            "empty_hooks_str",
            json!({"pre_launch": "", "post_exit": ""}),
        ),
    ] {
        let (st, created) = run_one(
            &deny_sched,
            &mut sess.diary,
            "ses_contracts",
            "t_empty_hooks",
            tool_call(
                "instance.create",
                json!({"id": id, "name": id, "mc_version": "1.21.1", "hooks": hooks}),
            ),
            HarnessMode::Default,
        )
        .await;
        assert_eq!(st, ToolResultStatus::Ok, "{id} should auto-approve");
        assert_eq!(created["id"], id);
    }

    // 2. Bug 7b: launcher.schema 返回准确 requires_l3 且对 direct_tool_redirect 返回真实 AI 工具 schema
    let (st, sc_create) = run_one(
        &deny_sched,
        &mut sess.diary,
        "ses_contracts",
        "t_sc_create",
        tool_call("launcher.schema", json!({"command": "instance.create"})),
        HarnessMode::Plan,
    )
    .await;
    assert_eq!(st, ToolResultStatus::Ok);
    assert_eq!(sc_create["requires_l3"], false);

    let (st, sc_update) = run_one(
        &deny_sched,
        &mut sess.diary,
        "ses_contracts",
        "t_sc_update",
        tool_call("launcher.schema", json!({"command": "instance.update"})),
        HarnessMode::Plan,
    )
    .await;
    assert_eq!(st, ToolResultStatus::Ok);
    assert_eq!(sc_update["requires_l3"], false);

    let (st, sc_cfg) = run_one(
        &deny_sched,
        &mut sess.diary,
        "ses_contracts",
        "t_sc_cfg",
        tool_call("launcher.schema", json!({"command": "config.update"})),
        HarnessMode::Plan,
    )
    .await;
    assert_eq!(st, ToolResultStatus::Ok);
    assert_eq!(sc_cfg["requires_l3"], "conditional");

    let (st, sc_mod) = run_one(
        &deny_sched,
        &mut sess.diary,
        "ses_contracts",
        "t_sc_mod",
        tool_call("launcher.schema", json!({"command": "mod.install"})),
        HarnessMode::Plan,
    )
    .await;
    assert_eq!(st, ToolResultStatus::Ok);
    assert_eq!(sc_mod["direct_tool"], "mod__install");
    assert!(sc_mod["schema"]["params_schema"]["properties"]
        .get("provider")
        .is_some());
    assert!(sc_mod["schema"]["params_schema"]["properties"]
        .get("project_id")
        .is_some());
    assert!(sc_mod["note"].as_str().is_some());

    let (st, sc_goal) = run_one(
        &deny_sched,
        &mut sess.diary,
        "ses_contracts",
        "t_sc_goal",
        tool_call("launcher.schema", json!({"command": "goal.update"})),
        HarnessMode::Plan,
    )
    .await;
    assert_eq!(st, ToolResultStatus::Ok);
    assert_eq!(sc_goal["direct_tool"], "goal__update");
    assert!(sc_goal["schema"]["params_schema"]["properties"]
        .get("goal")
        .is_some());

    // 3. Bug 7a: crash.analyze 无需 run_id，可直接按 instance_id 或 clone_id 离线分析磁盘崩溃报告
    let crash_dir = seed_root.join("crash-reports");
    fs::create_dir_all(&crash_dir).unwrap();
    fs::write(
        crash_dir.join("crash-2026-11-28_00.00.00-client.txt"),
        "---- Minecraft Crash Report ----\njava.lang.OutOfMemoryError: Java heap space\n",
    )
    .unwrap();
    let (st, formal_crash) = run_one(
        &deny_sched,
        &mut sess.diary,
        "ses_contracts",
        "t_crash_inst",
        tool_call("crash.analyze", json!({"instance_id": "seed_inst"})),
        HarnessMode::Plan,
    )
    .await;
    assert_eq!(st, ToolResultStatus::Ok);
    assert!(
        !formal_crash["findings"]
            .as_array()
            .expect("formal findings")
            .is_empty(),
        "expected OOM finding from on-disk crash report: {formal_crash}"
    );

    let clone_id = common::owned_clone(&deny_sched, &mut sess.diary, "seed_inst").await;
    let clone_crash_dir = f
        .core
        .paths()
        .unwrap()
        .data_root
        .join("clones")
        .join(&clone_id)
        .join("crash-reports");
    fs::create_dir_all(&clone_crash_dir).unwrap();
    fs::write(
        clone_crash_dir.join("crash-2026-11-28_00.00.01-client.txt"),
        "---- Minecraft Crash Report ----\njava.lang.OutOfMemoryError: Java heap space\n",
    )
    .unwrap();
    let (st, clone_crash) = run_one(
        &deny_sched,
        &mut sess.diary,
        "ses_contracts",
        "t_crash_clone",
        tool_call("crash.analyze", json!({"clone_id": &clone_id})),
        HarnessMode::Plan,
    )
    .await;
    assert_eq!(st, ToolResultStatus::Ok);
    assert!(
        !clone_crash["findings"]
            .as_array()
            .expect("clone findings")
            .is_empty(),
        "expected OOM finding from cloned on-disk crash report: {clone_crash}"
    );

    // 4. Bug 4: launcher.invoke 传 clone_id 省略 instance_id 时自动补注源 instance_id
    let (st, ws_list) = run_one(
        &deny_sched,
        &mut sess.diary,
        "ses_contracts",
        "t_invoke_clone_ws",
        tool_call(
            "launcher.invoke",
            json!({"command": "workspace.list", "params": {"clone_id": &clone_id, "rel_path": "config"}}),
        ),
        HarnessMode::Plan,
    )
    .await;
    assert_eq!(st, ToolResultStatus::Ok);
    assert!(ws_list.is_array());

    let (st, ci_err) = run_one(
        &deny_sched,
        &mut sess.diary,
        "ses_contracts",
        "t_invoke_clone_ci",
        tool_call(
            "launcher.invoke",
            json!({
                "command": "content.install",
                "params": {
                    "clone_id": &clone_id,
                    "content_kind": "shader",
                    "source": "bbsmc",
                    "project_id_or_slug": "bbsmc:../bad"
                }
            }),
        ),
        HarnessMode::Default,
    )
    .await;
    assert_eq!(st, ToolResultStatus::Error);
    // 到达 BBSMC 校验而非报错“缺少 instance_id”，证明已自动注入 instance_id
    assert!(ci_err["error"]["message"]
        .as_str()
        .is_some_and(|m| m.contains("BBSMC")));

    // 5. Bug 5: content.import_local 正式导入后中断本轮 TurnUndoTracker 快捷撤回锚点
    let l3_count = Arc::new(AtomicUsize::new(0));
    let l3_sched = ToolBatchScheduler::new(Arc::clone(&f.core), FrozenTools::build_default())
        .with_l3_approval_handler(Arc::new(CountingL3(
            Arc::clone(&l3_count),
            L3Decision::Approved,
        )));
    let drop_jar = f._temp.path().join("local_drop.jar");
    fs::write(&drop_jar, b"PK\x03\x04local-mod").unwrap();
    let mut undo = TurnUndoTracker::new("t_undo_import");
    // 先记录一次可撤回编辑，再触发 content.import_local
    let out1 = l3_sched
        .run_harness_batch(
            ToolBatch {
                session_id: "ses_contracts",
                turn_id: "t_undo_import",
                calls: &[tool_call(
                    "workspace.edit",
                    json!({"instance_id": "seed_inst", "rel_path": "config/settings.toml", "old": "value = 0", "new": "value = 1"}),
                )],
            },
            &mut sess.diary,
            &mut undo,
            CancellationToken::new(),
            None,
            HarnessMode::AutoEdit,
        )
        .await
        .unwrap();
    assert!(matches!(
        out1.results[0],
        DiaryEvent::ToolResult {
            status: ToolResultStatus::Ok,
            ..
        }
    ));
    assert!(
        !undo
            .turn_ref("seed_inst")
            .unwrap()
            .interrupted_by_external_write
    );
    let out2 = l3_sched
        .run_harness_batch(
            ToolBatch {
                session_id: "ses_contracts",
                turn_id: "t_undo_import",
                calls: &[tool_call(
                    "launcher.invoke",
                    json!({
                        "command": "content.import_local",
                        "params": {
                            "instance_id": "seed_inst",
                            "kind": "mods",
                            "paths": [&drop_jar]
                        }
                    }),
                )],
            },
            &mut sess.diary,
            &mut undo,
            CancellationToken::new(),
            None,
            HarnessMode::AutoEdit,
        )
        .await
        .unwrap();
    assert!(matches!(
        out2.results[0],
        DiaryEvent::ToolResult {
            status: ToolResultStatus::Ok,
            ..
        }
    ));
    assert!(
        undo.turn_ref("seed_inst")
            .unwrap()
            .interrupted_by_external_write,
        "content.import_local must interrupt formal turn undo anchor"
    );

    // 6. Bug 8: 副本 mc.launch 离线命中已验真 NeoForge 安装器（全关镜像绝不报 PAUSED_NO_MIRROR）且尊重自定义 MirrorRegistry
    let pool = SharedPool::from_data_root(&f.core.paths().unwrap().data_root);
    let vjson = pool.version_json_path("1.21.1").unwrap();
    fs::create_dir_all(vjson.parent().unwrap()).unwrap();
    fs::write(
        &vjson,
        serde_json::to_vec(&json!({
            "id": "1.21.1",
            "mainClass": "net.minecraft.client.main.Main",
            "javaVersion": { "component": "java-runtime-delta", "majorVersion": 21 },
            "downloads": {},
            "libraries": []
        }))
        .unwrap(),
    )
    .unwrap();
    let client_jar = pool.client_jar_path("1.21.1").unwrap();
    fs::create_dir_all(client_jar.parent().unwrap()).unwrap();
    fs::write(&client_jar, b"fake-client").unwrap();

    // 构造合法未压缩 ZIP（含 version.json）作为本地已验真 NeoForge 安装器
    let nf_profile =
        br#"{"mainClass":"cpw.mods.bootstraplauncher.BootstrapLauncher","libraries":[]}"#;
    let nf_zip = build_stored_zip("version.json", nf_profile);
    let nf_rel = "net/neoforged/neoforge/21.1.90/neoforge-21.1.90-installer.jar";
    let nf_path = pool.library_path(nf_rel).unwrap();
    fs::create_dir_all(nf_path.parent().unwrap()).unwrap();
    fs::write(&nf_path, &nf_zip).unwrap();
    record_verified_installer_sha256(
        pool.pool_root(),
        nf_rel,
        &hex::encode(Sha256::digest(&nf_zip)),
    )
    .unwrap();

    let mut nf_cfg = InstanceConfig::new(
        "nf_offline",
        "Offline NF",
        "2026-11-28T00:00:00Z",
        GameSpec {
            mc_version: "1.21.1".into(),
            loader: LoaderKind::NeoForge,
            loader_version: "21.1.90".into(),
        },
    );
    let fake_java = f._temp.path().join("fake_java");
    fs::write(&fake_java, b"#!/bin/sh\nexit 0\n").unwrap();
    nf_cfg.runtime.java_mode = dmc_core::JavaMode::Custom;
    nf_cfg.runtime.java_path = fake_java.display().to_string();
    f.core.create_instance(&nf_cfg).await.unwrap();
    let nf_clone = common::owned_clone(&l3_sched, &mut sess.diary, "nf_offline").await;

    // 关闭所有镜像：本地已验真缓存应被离线解析，绝不返回 PAUSED_NO_MIRROR（无账号时应推进至后续账号校验）
    f.core.set_mirror_enabled("bmclapi", false).await.unwrap();
    f.core.set_mirror_enabled("mojang", false).await.unwrap();
    let (st, launch_res) = run_one(
        &l3_sched,
        &mut sess.diary,
        "ses_contracts",
        "t_nf_offline_launch",
        tool_call("mc.launch", json!({"clone_id": &nf_clone})),
        HarnessMode::Default,
    )
    .await;
    assert_eq!(st, ToolResultStatus::Error);
    assert_ne!(
        launch_res["error"]["code"],
        ErrorCode::PausedNoMirror.as_str(),
        "cached NeoForge installer must resolve offline without PAUSED_NO_MIRROR: {launch_res}"
    );

    // 注册自定义高优先级 MirrorRegistry 指向本地 axum Fabric Meta：即使 bmclapi/mojang 全关也能经 MirrorRegistry 成功解析加载器
    let fabric_hits = Arc::new(AtomicUsize::new(0));
    let fabric_hits_srv = Arc::clone(&fabric_hits);
    let app = axum::Router::new().route(
        "/fabric/v2/versions/loader/1.21.1/0.16.10/profile/json",
        axum::routing::get(move || {
            let hits = Arc::clone(&fabric_hits_srv);
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                axum::Json(json!({
                    "mainClass": "net.fabricmc.loader.impl.launch.knot.KnotClient",
                    "libraries": []
                }))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/fabric", listener.local_addr().unwrap());
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    struct CustomFabricMirror(String);
    #[async_trait]
    impl DownloadMirror for CustomFabricMirror {
        fn id(&self) -> &'static str {
            "custom_test_mirror"
        }
        fn display_name(&self) -> &'static str {
            "Custom Test Mirror"
        }
        fn priority(&self) -> i32 {
            200
        }
        fn rewrite_url(&self, original_url: &str, _kind: AssetKind) -> Option<String> {
            original_url
                .contains("meta.fabricmc.net")
                .then(|| self.0.clone())
        }
    }
    f.core
        .mirrors()
        .register_with_priority(Arc::new(CustomFabricMirror(base)), true, Some(200));

    let mut fab_cfg = InstanceConfig::new(
        "fab_mirror",
        "Custom Mirror Fabric",
        "2026-11-28T00:00:00Z",
        GameSpec {
            mc_version: "1.21.1".into(),
            loader: LoaderKind::Fabric,
            loader_version: "0.16.10".into(),
        },
    );
    fab_cfg.runtime.java_mode = dmc_core::JavaMode::Custom;
    fab_cfg.runtime.java_path = fake_java.display().to_string();
    f.core.create_instance(&fab_cfg).await.unwrap();
    let fab_clone = common::owned_clone(&l3_sched, &mut sess.diary, "fab_mirror").await;
    let (st, fab_res) = run_one(
        &l3_sched,
        &mut sess.diary,
        "ses_contracts",
        "t_fab_custom_mirror",
        tool_call("mc.launch", json!({"clone_id": &fab_clone})),
        HarnessMode::Default,
    )
    .await;
    srv.abort();
    assert_eq!(st, ToolResultStatus::Error);
    assert_eq!(
        fabric_hits.load(Ordering::SeqCst),
        1,
        "clone mc.launch must query custom mirror registered in MirrorRegistry: {fab_res}"
    );
    assert_ne!(fab_res["error"]["code"], ErrorCode::PausedNoMirror.as_str());
}

/// 构造单个未压缩（Stored）条目的最小合法 ZIP 字节流，供离线安装器缓存测试使用。
fn build_stored_zip(name: &str, data: &[u8]) -> Vec<u8> {
    fn crc32(bytes: &[u8]) -> u32 {
        let mut crc = 0xffff_ffff_u32;
        for &b in bytes {
            crc ^= u32::from(b);
            for _ in 0..8 {
                crc = if (crc & 1) != 0 {
                    (crc >> 1) ^ 0xedb8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }
    let crc = crc32(data);
    let name_bytes = name.as_bytes();
    let mut out = Vec::new();
    // Local file header
    out.extend_from_slice(&0x0403_4b50_u32.to_le_bytes());
    out.extend_from_slice(&20_u16.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes());
    out.extend_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes());
    out.extend_from_slice(name_bytes);
    out.extend_from_slice(data);
    let cd_offset = out.len() as u32;
    // Central directory header
    out.extend_from_slice(&0x0201_4b50_u32.to_le_bytes());
    out.extend_from_slice(&20_u16.to_le_bytes());
    out.extend_from_slice(&20_u16.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes());
    out.extend_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes());
    out.extend_from_slice(&0_u32.to_le_bytes());
    out.extend_from_slice(&0_u32.to_le_bytes());
    out.extend_from_slice(name_bytes);
    let cd_size = (out.len() as u32) - cd_offset;
    // End of central directory
    out.extend_from_slice(&0x0605_4b50_u32.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes());
    out.extend_from_slice(&1_u16.to_le_bytes());
    out.extend_from_slice(&1_u16.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes());
    out
}
