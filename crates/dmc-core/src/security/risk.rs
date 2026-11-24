//! Command risk classification. The dispatcher supplies trusted roots and loaded
//! configurations after decoding parameters. Targets are never deserialized from IPC.

use std::path::Path;

use super::sandbox::resolve_target;
use crate::error::{DmcError, DmcResult};
use crate::types::{AppConfig, InstanceConfig, RiskLevel, SandboxAccessMode};

pub enum RiskTarget<'a> {
    /// A command with no filesystem target (for example, listing instances).
    NoPath,
    /// A dedicated operation on an explicit host directory.
    HostPath(&'a Path),
    /// Instance root chosen by the core. Omit `relative` for a whole-instance command.
    Instance {
        root: &'a Path,
        relative: Option<&'a Path>,
        is_clone: bool,
    },
    /// Compare both complete, typed configurations to detect hooks inside a larger patch.
    InstanceConfig {
        current: &'a InstanceConfig,
        proposed: &'a InstanceConfig,
        is_clone: bool,
    },
    GlobalConfig {
        current: &'a AppConfig,
        proposed: &'a AppConfig,
    },
}

fn invalid_target() -> DmcError {
    DmcError::invalid_params("This command requires a matching, resolved risk target.")
}

fn read_only(command: &str) -> bool {
    matches!(
        command,
        "workspace.read"
            | "workspace.search"
            | "workspace.list"
            | "saves.list"
            | "saves.read"
            | "instance.list"
            | "instance.get"
            | "instance.diff_clone"
            | "config.get"
            | "config.schema"
            | "mod.list"
            | "content.search"
            | "content.get"
            | "jar.inspect"
            | "crash.analyze"
            | "log.read"
            | "snapshot.list"
            | "auth.list"
            | "java.list"
            | "java.scan"
            | "artifact.read"
    )
}

fn ordinary_instance_command(command: &str) -> bool {
    read_only(command)
        || matches!(
            command,
            "mod.install"
                | "mod.remove"
                | "mod.toggle"
                | "mod.update"
                | "mod.batch_update"
                | "mc.launch"
                | "mc.stop"
                | "instance.clone"
                | "instance.apply_clone"
                | "snapshot.create"
                | "snapshot.rollback"
                | "saves.backup"
                | "workspace.write"
                | "workspace.edit"
                | "workspace.delete"
                | "workspace.remove"
        )
}

/// This evaluates risk, not approval. A sandbox failure is an error at every tier.
/// Unknown command/target combinations cannot acquire a `Safe` classification.
pub fn evaluate_risk(command: &str, target: RiskTarget<'_>) -> DmcResult<RiskLevel> {
    use RiskLevel::{Confirm, Critical, Safe};

    match target {
        RiskTarget::GlobalConfig { current, proposed } if command == "config.update" => {
            Ok(if current.data_root != proposed.data_root {
                Critical
            } else {
                Safe
            })
        }
        RiskTarget::InstanceConfig {
            current, proposed, ..
        } if matches!(
            command,
            "instance.update" | "instance.update_config" | "instance.set_hooks"
        ) =>
        {
            Ok(if current.hooks != proposed.hooks {
                Confirm
            } else {
                Safe
            })
        }
        RiskTarget::HostPath(path) => {
            if command.starts_with("workspace.") {
                return Err(DmcError::sandbox_violation(
                    "Workspace commands require an instance-relative path.",
                ));
            }
            if !path.as_os_str().is_empty()
                && matches!(
                    command,
                    "config.set_data_root"
                        | "config.switch_data_root"
                        | "instance.import"
                        | "instance.export"
                )
            {
                Ok(Critical)
            } else {
                Err(invalid_target())
            }
        }
        RiskTarget::Instance {
            root,
            relative,
            is_clone,
        } => {
            let workspace = command.starts_with("workspace.");
            let save_command = command.starts_with("saves.");
            let actual = match relative {
                Some(relative) => {
                    let mode = if workspace {
                        SandboxAccessMode::PlayerContent
                    } else {
                        SandboxAccessMode::CoreInternal
                    };
                    Some(resolve_target(root, relative, mode)?)
                }
                None if workspace || (save_command && command != "saves.list") => {
                    return Err(invalid_target())
                }
                None => None,
            };
            if matches!(command, "instance.delete" | "instance.remove") {
                return Ok(if is_clone { Safe } else { Critical });
            }
            if command == "instance.discard_clone" {
                return if is_clone {
                    Ok(Safe)
                } else {
                    Err(invalid_target())
                };
            }
            if matches!(
                command,
                "saves.delete" | "saves.remove" | "saves.restore" | "saves.overwrite"
            ) {
                return Ok(if is_clone { Safe } else { Critical });
            }
            if !ordinary_instance_command(command) {
                return Err(invalid_target());
            }
            if !is_clone
                && !read_only(command)
                && command != "saves.backup"
                && actual.is_some_and(|target| target.touches_saves)
            {
                return Ok(Critical);
            }
            Ok(Safe)
        }
        RiskTarget::NoPath
            if !command.starts_with("workspace.")
                && !command.starts_with("saves.")
                && (read_only(command) || command == "instance.create") =>
        {
            Ok(Safe)
        }
        _ => Err(invalid_target()),
    }
}

#[cfg(test)]
mod tests {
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
}
