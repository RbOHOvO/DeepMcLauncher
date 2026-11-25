//! Command risk classification. The dispatcher supplies trusted roots and loaded
//! configurations after decoding parameters. Targets are never deserialized from IPC.

use std::path::Path;

use super::sandbox::resolve_target;
use crate::error::{DmcError, DmcResult};
use crate::types::{AppConfig, HooksSpec, InstanceConfig, RiskLevel, SandboxAccessMode};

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
    /// Proposed configuration for `instance.create` (inspected for non-empty `[hooks]`, A24).
    CreateInstance { proposed: &'a InstanceConfig },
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
        RiskTarget::CreateInstance { proposed } if command == "instance.create" => {
            Ok(if proposed.hooks != HooksSpec::default() {
                Confirm
            } else {
                Safe
            })
        }
        RiskTarget::InstanceConfig { proposed, .. } if command == "instance.create" => {
            Ok(if proposed.hooks != HooksSpec::default() {
                Confirm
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
                && read_only(command) =>
        {
            Ok(Safe)
        }
        _ => Err(invalid_target()),
    }
}

#[cfg(test)]
#[path = "tests/risk.rs"]
mod tests;
