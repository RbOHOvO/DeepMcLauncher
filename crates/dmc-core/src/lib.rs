//! DeepMinecraft 纯核心启动器引擎（`dmc-core`）。
//!
//! 严格遵守 INV-01 红线：本 Crate **零 AI 依赖**，编译期保证不配置任何 API Key 时
//! 100% 传统启动器能力（存储、安全脱敏、双源下载、三类登录、Java 匹配与 MC 启动）均可独立编译运行。
//! 后端统一保持 `instance` 语义，前端中文界面展示为「版本」。

pub mod app;
pub mod auth;
pub mod commands;
pub mod content;
pub mod error;
pub mod events;
pub mod java;
pub mod mc;
pub mod net;
pub mod security;
pub mod storage;
pub mod traits;
pub mod types;

pub use app::AppCore;
pub use commands::{
    export_command_schemas, is_forbidden_http_command, CommandDispatcher, DispatchChannel,
    L3ApprovalHandler, L3ApprovalRequest, L3Decision,
};
pub use error::{DmcError, DmcResult, ErrorCode};
pub use events::{
    AppCapabilitiesEvent, DmcEventEnvelope, EventBus, McLogBatch, McProcessStateEvent,
    TaskProgressBatch, TaskProgressItem, UiSlotItem, TAURI_EVENT_NAME, TOPIC_AI_STREAM_DELTA,
    TOPIC_APP_CAPABILITIES, TOPIC_MC_LOG_BATCH, TOPIC_MC_PROCESS_STATE, TOPIC_TASK_PROGRESS_BATCH,
};
pub use traits::{AuthProvider, DownloadMirror, JarMetaParser, ModLoader, ReadOnlyZipIndex};
pub use types::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dmc_error_serializes_screaming_snake_case_and_exit_codes() {
        let busy = DmcError::instance_busy("instance is running")
            .with_hint("Use instance.clone or close the game first.");
        let json = serde_json::to_value(&busy).expect("serialize DmcError");
        assert_eq!(json["code"], "INSTANCE_BUSY");
        assert_eq!(json["retryable"], true);
        assert_eq!(json["hint"], "Use instance.clone or close the game first.");
        assert_eq!(busy.exit_code(), 1);
        assert_eq!(ErrorCode::InvalidParams.exit_code(), 2);
        assert_eq!(ErrorCode::ConfirmationRequired.exit_code(), 3);
        assert_eq!(ErrorCode::GuiNotConnected.exit_code(), 4);
        assert_eq!(ErrorCode::ApprovalDenied.exit_code(), 4);
        assert_eq!(ErrorCode::ApprovalTimeout.exit_code(), 4);
    }

    #[test]
    fn instance_config_roundtrips_toml_with_mutation_rev() {
        let mut cfg = InstanceConfig::new(
            "inst_01JXYZ",
            "Create Survival",
            "2026-11-24T10:00:00Z",
            GameSpec {
                mc_version: "1.21.1".to_string(),
                loader: LoaderKind::Fabric,
                loader_version: "0.16.10".to_string(),
            },
        );
        cfg.group = "Daily".to_string();
        cfg.starred = true;
        cfg.mutation_rev = 7;

        let encoded = toml::to_string_pretty(&cfg).expect("serialize instance.toml");
        let decoded: InstanceConfig = toml::from_str(&encoded).expect("deserialize instance.toml");
        assert_eq!(decoded, cfg);
        assert_eq!(decoded.mutation_rev, 7);
        assert_eq!(decoded.game.loader, LoaderKind::Fabric);
    }

    #[test]
    fn launch_auth_tokens_and_secret_debug_never_leak_plaintext() {
        let secret_token = "eyJhbGciOiJIUzI1NiJ9.super_secret_token_999";
        let tokens = LaunchAuthTokens {
            username: "Steve".to_string(),
            uuid: "00000000-0000-0000-0000-000000000001".to_string(),
            access_token: secret_token.to_string(),
            user_type: "msa".to_string(),
            extra_jvm_args: vec!["-Dfoo=bar".to_string()],
        };
        let debug_out = format!("{tokens:?}");
        assert!(!debug_out.contains(secret_token));
        assert!(debug_out.contains("<REDACTED:mc_token>"));

        let secret = RedactedSecret::new("sk-live-secret-key-123456");
        assert_eq!(format!("{secret:?}"), "<REDACTED:secret>");
        assert_eq!(format!("{secret}"), "<REDACTED:secret>");
        assert!(!format!("{secret:?}").contains("sk-live-secret-key-123456"));
    }

    #[tokio::test]
    async fn event_bus_publishes_and_receives_envelopes() {
        let core = AppCore::with_defaults();
        let mut rx = core.events().subscribe();
        let batch = McLogBatch {
            run_id: "run_01".to_string(),
            seq: 1,
            dropped_frames: 0,
            lines: vec!["[INFO] Minecraft started".to_string()],
        };

        core.events().publish_typed(TOPIC_MC_LOG_BATCH, &batch);
        let received = rx.recv().await.expect("receive event envelope");
        assert_eq!(received.topic, TOPIC_MC_LOG_BATCH);
        assert_eq!(received.payload["run_id"], "run_01");
    }
}
