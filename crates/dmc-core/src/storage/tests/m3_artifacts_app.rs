//! Application and command dispatch tests for artifact sessions and shared configuration.

use super::*;
use crate::{AppCore, CallRequest, CommandDispatcher, DispatchChannel};
use serde_json::json;
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn dispatch_uses_trusted_session_and_never_decodes_session_from_params() {
    let temp = tempfile::tempdir().unwrap();
    let core = AppCore::open(FsPaths::from_roots(
        temp.path().join("app"),
        temp.path().join("data"),
    ))
    .unwrap();
    let summary = core
        .write_redacted_artifact("allowed", "result")
        .await
        .unwrap();
    let dispatcher = CommandDispatcher::new(core, DispatchChannel::LocalHttpApi);
    let mut req = CallRequest {
        command: "artifact.read".into(),
        params: json!({"artifact_id": summary.artifact_id}),
        confirm_token: None,
    };
    let token = CancellationToken::new();
    assert_eq!(
        dispatcher
            .dispatch(req.clone(), token.clone())
            .await
            .unwrap_err()
            .code,
        ErrorCode::SandboxViolation
    );
    assert_eq!(
        dispatcher
            .dispatch_for_session(req.clone(), token.clone(), "other")
            .await
            .unwrap_err()
            .code,
        ErrorCode::SandboxViolation
    );
    assert_eq!(
        dispatcher
            .dispatch_for_session(req.clone(), token.clone(), "allowed")
            .await
            .unwrap()["lines"][0],
        "result"
    );
    req.params["session_id"] = json!("allowed");
    assert_eq!(
        dispatcher
            .dispatch_for_session(req, token, "allowed")
            .await
            .unwrap_err()
            .code,
        ErrorCode::InvalidParams
    );
    let schemas = crate::commands::export_command_schemas(None).unwrap();
    assert_eq!(schemas["artifact.read"]["offline_supported"], false);
    assert!(schemas["artifact.read"]["params_schema"]["properties"]
        .get("session_id")
        .is_none());
    for command in [
        "jar.inspect",
        "workspace.write",
        "workspace.search",
        "mod.list",
        "mod.toggle",
        "mod.remove",
        "crash.analyze",
    ] {
        let schema = &schemas[command]["params_schema"];
        assert!(
            schema["properties"].get("clone_id").is_some(),
            "{command}: {schema}"
        );
        assert!(!schema["required"]
            .as_array()
            .unwrap()
            .contains(&json!("clone_id")));
    }
}

#[tokio::test]
async fn artifact_fork_copies_only_selected_owned_ids() {
    let temp = tempfile::tempdir().unwrap();
    let paths = FsPaths::from_roots(temp.path().join("app"), temp.path().join("data"));
    let core = AppCore::open(paths).unwrap();
    let selected = core
        .write_redacted_artifact("source", "selected")
        .await
        .unwrap()
        .artifact_id;
    let skipped = core
        .write_redacted_artifact("source", "unlisted")
        .await
        .unwrap()
        .artifact_id;
    let foreign = core
        .write_redacted_artifact("other", "foreign")
        .await
        .unwrap()
        .artifact_id;
    let ids = [selected.clone(), selected.clone(), foreign.clone()];
    assert_eq!(
        core.clone_artifacts_for_fork("source", "fork", &ids)
            .await
            .unwrap(),
        std::slice::from_ref(&selected)
    );
    let store = core.artifact_store().unwrap();
    assert_eq!(
        store
            .read_artifact_page("fork", &selected, 0, 10)
            .unwrap()
            .lines,
        ["selected"]
    );
    for id in [skipped, foreign] {
        assert_eq!(
            store
                .read_artifact_page("fork", &id, 0, 10)
                .unwrap_err()
                .code,
            ErrorCode::SandboxViolation
        );
    }
}

#[tokio::test]
async fn mutate_config_merges_updates_and_returns_its_committed_state() {
    let temp = tempfile::tempdir().unwrap();
    let paths = FsPaths::from_roots(temp.path().join("app"), temp.path().join("data"));
    let core = AppCore::open(paths.clone()).unwrap();
    let (mirror, network) = tokio::join!(
        core.mutate_config(|config| {
            config.mirrors.bmclapi.enabled = true;
            Ok(())
        }),
        core.mutate_config(|config| {
            config.network.max_concurrency = 3;
            Ok(())
        }),
    );
    assert!(mirror.unwrap().mirrors.bmclapi.enabled);
    assert_eq!(network.unwrap().network.max_concurrency, 3);
    let saved = ConfigStore::new(&paths.app_dir).load().unwrap();
    assert!(saved.mirrors.bmclapi.enabled);
    assert_eq!(saved.network.max_concurrency, 3);
}
