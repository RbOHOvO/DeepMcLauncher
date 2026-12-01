//! Command risk classification tests.

use super::*;
use crate::error::ErrorCode;
use crate::types::{GameSpec, LoaderKind};

#[test]
fn global_path_change_and_external_import_are_critical() {
    let current = AppConfig::default();
    let mut proposed = current.clone();
    proposed.network.doh_enabled = !current.network.doh_enabled;
    let risk = |proposed: &AppConfig| {
        evaluate_risk(
            "config.update",
            RiskTarget::GlobalConfig {
                current: &current,
                proposed,
            },
        )
        .unwrap()
    };
    assert_eq!(risk(&proposed), RiskLevel::Safe);
    let mut proxy_change = current.clone();
    proxy_change.network.proxy_kind = crate::types::ProxyKind::Http;
    proxy_change.network.proxy_host = Some("127.0.0.1".into());
    proxy_change.network.proxy_port = Some(7890);
    assert_eq!(risk(&proxy_change), RiskLevel::Confirm);
    proposed.data_root = Some("disk".into());
    assert_eq!(risk(&proposed), RiskLevel::Critical);
    assert_eq!(
        evaluate_risk(
            "instance.import",
            RiskTarget::HostPath(Path::new("external"))
        )
        .unwrap(),
        RiskLevel::Critical
    );
    assert_eq!(
        evaluate_risk(
            "instance.scan_external_mc",
            RiskTarget::HostPath(Path::new("external"))
        )
        .unwrap(),
        RiskLevel::Critical
    );
    assert!(evaluate_risk("instance.scan_external_mc", RiskTarget::NoPath).is_err());
    assert_eq!(
        evaluate_risk(
            "workspace.edit",
            RiskTarget::HostPath(Path::new("external"))
        )
        .unwrap_err()
        .code,
        ErrorCode::SandboxViolation
    );
    assert!(evaluate_risk("config.update", RiskTarget::NoPath).is_err());
}

#[test]
fn detects_hooks_inside_an_ordinary_config_update() {
    let current = InstanceConfig::new(
        "id",
        "name",
        "now",
        GameSpec {
            mc_version: "1".into(),
            loader: LoaderKind::Vanilla,
            loader_version: String::new(),
        },
    );
    let mut proposed = current.clone();
    let risk = |proposed: &InstanceConfig, is_clone| {
        evaluate_risk(
            "instance.update",
            RiskTarget::InstanceConfig {
                current: &current,
                proposed,
                is_clone,
            },
        )
        .unwrap()
    };
    proposed.runtime.max_memory_mb += 10;
    assert_eq!(risk(&proposed, false), RiskLevel::Safe);
    proposed.hooks.post_exit = "hook".into();
    assert_eq!(risk(&proposed, false), RiskLevel::Confirm);
    assert_eq!(risk(&proposed, true), RiskLevel::Confirm);

    // A24: instance.create must inspect proposed [hooks] and reject blind NoPath classification.
    assert!(evaluate_risk("instance.create", RiskTarget::NoPath).is_err());
    assert_eq!(
        evaluate_risk(
            "instance.create",
            RiskTarget::CreateInstance { proposed: &current },
        )
        .unwrap(),
        RiskLevel::Safe
    );
    assert_eq!(
        evaluate_risk(
            "instance.create",
            RiskTarget::CreateInstance {
                proposed: &proposed,
            },
        )
        .unwrap(),
        RiskLevel::Confirm
    );
}

#[test]
fn formal_saves_dedicated_and_workspace_commands_are_distinct() {
    let root = tempfile::tempdir().unwrap();
    let risk = |command: &str, relative: Option<&str>, is_clone| {
        evaluate_risk(
            command,
            RiskTarget::Instance {
                root: root.path(),
                relative: relative.map(Path::new),
                is_clone,
            },
        )
    };
    assert_eq!(
        risk("saves.restore", Some("SaVes/world"), false).unwrap(),
        RiskLevel::Critical
    );
    assert_eq!(
        risk("workspace.delete", Some("SaVes/world"), false)
            .unwrap_err()
            .code,
        ErrorCode::SandboxViolation
    );
    assert_eq!(
        risk("workspace.edit", Some("../escape"), true)
            .unwrap_err()
            .code,
        ErrorCode::SandboxViolation
    );
    assert_eq!(
        risk("saves.delete", Some("../escape"), false)
            .unwrap_err()
            .code,
        ErrorCode::SandboxViolation
    );
    assert_eq!(
        risk("saves.backup", Some("saves/world"), false).unwrap(),
        RiskLevel::Safe
    );
    assert_eq!(
        risk("saves.delete", Some("saves/world"), true).unwrap(),
        RiskLevel::Safe
    );
    assert_eq!(
        risk("instance.delete", None, false).unwrap(),
        RiskLevel::Critical
    );
    assert_eq!(
        risk("mod.install", Some("mods/a.jar"), false).unwrap(),
        RiskLevel::Safe
    );
    assert!(risk("unknown.write", Some("mods/a.jar"), false).is_err());
    assert!(evaluate_risk("instance.delete", RiskTarget::NoPath).is_err());
}

#[cfg(unix)]
#[test]
fn write_classification_uses_resolved_target() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("SAVES")).unwrap();
    std::os::unix::fs::symlink(root.path().join("SAVES"), root.path().join("alias")).unwrap();
    assert_eq!(
        evaluate_risk(
            "snapshot.rollback",
            RiskTarget::Instance {
                root: root.path(),
                relative: Some(Path::new("alias/level.dat")),
                is_clone: false,
            }
        )
        .unwrap(),
        RiskLevel::Critical
    );
}
