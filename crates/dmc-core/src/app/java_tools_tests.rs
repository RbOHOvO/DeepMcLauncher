//! 外置登录组件的离线校验、首次准备与桌面重试命令回归测试。

use std::fs;

use serde_json::json;
use tempfile::TempDir;
use tokio::sync::broadcast::error::TryRecvError;

use super::*;
use crate::commands::{export_command_schemas, CommandDispatcher, DispatchChannel};
use crate::storage::{sha256_file_sync, FsPaths};
use crate::CallRequest;

fn fixture() -> (TempDir, AppCore, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let paths = FsPaths::from_roots(dir.path().join("app"), dir.path().join("data"));
    let jar = managed_injector_path(&paths.data_root);
    let core = AppCore::open(paths).unwrap();
    for mirror in ["bmclapi", "mojang"] {
        assert!(core.mirrors().set_mirror_enabled(mirror, false));
    }
    (dir, core, jar)
}

#[tokio::test]
async fn clean_install_rejects_missing_jar_and_explains_how_to_retry() {
    let (_dir, core, jar) = fixture();
    let err = verify_javaagent_jar_present(&jar, &jar).await.unwrap_err();
    assert!(err.message.contains("缺失"));
    assert!(!err.message.contains("ensure_authlib_injector_jar"));
    assert_eq!(err.hint.as_deref(), Some(INJECTOR_RETRY_HINT));

    let args = [format!(
        "-javaagent:{}=https://example.invalid/",
        jar.display()
    )];
    let err = core
        .prepare_launch_javaagents(&args, &CancellationToken::new())
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::PausedNoMirror);
    assert!(err.message.contains("开启下载源"));
    assert_eq!(err.hint.as_deref(), Some(INJECTOR_RETRY_HINT));
}

#[tokio::test]
async fn corrupt_nonempty_managed_agent_requires_digest_while_other_agents_only_require_bytes() {
    let (dir, _core, jar) = fixture();
    fs::create_dir_all(jar.parent().unwrap()).unwrap();
    fs::write(&jar, b"corrupt").unwrap();
    let err = verify_javaagent_jar_present(&jar, &jar).await.unwrap_err();
    assert!(err.message.contains("SHA-256"));
    assert_eq!(err.hint.as_deref(), Some(INJECTOR_RETRY_HINT));

    let other = dir.path().join("custom-agent.jar");
    fs::copy(&jar, &other).unwrap();
    verify_javaagent_jar_present(&other, &jar).await.unwrap();
    fs::write(&other, []).unwrap();
    assert_eq!(
        verify_javaagent_jar_present(&other, &jar)
            .await
            .unwrap_err()
            .code,
        ErrorCode::AuthFailed
    );
}

#[tokio::test]
async fn matching_local_jar_skips_downloader_with_no_mirrors() {
    let (_dir, core, jar) = fixture();
    fs::create_dir_all(jar.parent().unwrap()).unwrap();
    fs::write(&jar, b"local verified fixture").unwrap();
    let digest = format!(" {} ", sha256_file_sync(&jar).unwrap());
    let mut events = core.events().subscribe();
    let path = core
        .ensure_authlib_injector_jar("invalid URL", &digest, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(path, jar);
    assert!(matches!(events.try_recv(), Err(TryRecvError::Empty)));
}

#[tokio::test]
async fn desktop_retry_dispatches_repair_and_preserves_paused_code() {
    let (_dir, core, jar) = fixture();
    fs::create_dir_all(jar.parent().unwrap()).unwrap();
    fs::write(&jar, b"bad").unwrap();
    let command = "auth.prepare_yggdrasil_injector";
    let schema = export_command_schemas(Some(command)).unwrap();
    assert_eq!(schema[command]["risk_policy"], "safe");
    let dispatcher = CommandDispatcher::new(core, DispatchChannel::DesktopUi);
    let err = dispatcher
        .dispatch(
            CallRequest {
                command: command.into(),
                params: json!({}),
                confirm_token: None,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::PausedNoMirror);
    assert_eq!(err.hint.as_deref(), Some(INJECTOR_RETRY_HINT));
}

#[tokio::test]
async fn cancelled_component_repair_keeps_cancelled_code_and_retry_hint() {
    let (_dir, core, _jar) = fixture();
    let cancel = CancellationToken::new();
    cancel.cancel();
    let err = core
        .ensure_default_authlib_injector_jar(cancel)
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::Cancelled);
    assert!(err.message.contains("已取消"));
    assert_eq!(err.hint.as_deref(), Some(INJECTOR_RETRY_HINT));
}
