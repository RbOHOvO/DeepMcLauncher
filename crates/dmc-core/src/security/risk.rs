//! 命令风险分级器（L1 `Safe` / L2 `Confirm` / L3 `Critical`，守卫 INV-03）。
//!
//! 仅接收由后端核心在解码参数后注入的受信任根目录与完整强类型配置，绝不直接从外部 IPC 反序列化目标；
//! 任何未知命令或目标组合一律报错拒绝，绝不可能默认滑落为 `Safe`。

use std::path::Path;

use super::sandbox::resolve_target;
use crate::error::{DmcError, DmcResult};
use crate::types::{AppConfig, HooksSpec, InstanceConfig, RiskLevel, SandboxAccessMode};

/// 供 `evaluate_risk` 判定命令风险等级的受信任目标上下文。
pub enum RiskTarget<'a> {
    /// 不涉及任何宿主机或实例文件路径的纯查询命令（如枚举实例、读取配置）。
    NoPath,
    /// 显式访问宿主机任意目录的专用命令（如切换 `DataRoot`、导入/导出整合包，定级为 L3）。
    HostPath(&'a Path),
    /// 由核心解析选定的实例或隔离副本目录（`relative` 为 `None` 表示整实例级操作）。
    Instance {
        /// 实例或副本的真实根目录。
        root: &'a Path,
        /// 实例内相对路径（若有）。
        relative: Option<&'a Path>,
        /// 是否为隔离副本（副本内删除不触碰正式存档，但仍受沙盒路径约束）。
        is_clone: bool,
    },
    /// 新建实例时的拟写入配置（只要携带非空 `[hooks]` 脚本即升级为 L2 `Confirm`）。
    CreateInstance {
        /// 拟创建的完整实例配置。
        proposed: &'a InstanceConfig,
    },
    /// 更新实例配置前后的完整对比（用于在大补丁中精准识别 `[hooks]` 变更）。
    InstanceConfig {
        /// 当前磁盘上的实例配置。
        current: &'a InstanceConfig,
        /// 拟保存的新实例配置。
        proposed: &'a InstanceConfig,
        /// 是否针对隔离副本。
        is_clone: bool,
    },
    /// 更新全局配置前后的完整对比（修改 `data_root` 升级为 L3 `Critical`）。
    GlobalConfig {
        /// 当前生效的全局配置。
        current: &'a AppConfig,
        /// 拟保存的新全局配置。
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
            | "mod.resolve_icons"
            | "content.search"
            | "content.get"
            | "mc.preflight"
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
                | "snapshot.delete"
                | "snapshot.rollback"
                | "saves.backup"
                | "workspace.write"
                | "workspace.edit"
                | "workspace.delete"
                | "workspace.remove"
        )
}

/// 对单条命令及其受信任目标执行 L1–L3 风险分级（沙盒越界在任何层级均直接返回错误，不进入审批）。
pub fn evaluate_risk(command: &str, target: RiskTarget<'_>) -> DmcResult<RiskLevel> {
    use RiskLevel::{Confirm, Critical, Safe};

    match target {
        RiskTarget::GlobalConfig { current, proposed } if command == "config.update" => {
            if current.data_root != proposed.data_root {
                Ok(Critical)
            } else if current.network.proxy_kind != proposed.network.proxy_kind
                || current.network.proxy_host != proposed.network.proxy_host
                || current.network.proxy_port != proposed.network.proxy_port
                || current.network.proxy_cred_key != proposed.network.proxy_cred_key
            {
                Ok(Confirm)
            } else {
                Ok(Safe)
            }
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
                        | "instance.scan_external_mc"
                        | "instance.import_external_mc"
                        | "instance.create_shortcut"
                        | "content.import_local"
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
