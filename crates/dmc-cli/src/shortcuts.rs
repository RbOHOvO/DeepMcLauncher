//! 定义常用 CLI 快捷命令，并生成与通用调用完全相同的请求信封。

use std::path::PathBuf;

use clap::{Subcommand, ValueEnum};
use dmc_core::{CallRequest, DmcError, DmcResult};
use serde::Serialize;
use serde_json::{json, Value};

/// 与核心加载器命名一致的 CLI 选项。
#[derive(Clone, Copy, Debug, Serialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Loader {
    /// 原版。
    Vanilla,
    /// Fabric。
    Fabric,
    /// NeoForge。
    Neoforge,
    /// Forge。
    Forge,
    /// Quilt。
    Quilt,
}

/// 实例快捷操作。
#[derive(Debug, Subcommand)]
pub enum Instance {
    /// 列出实例。
    List,
    /// 创建实例。
    Create {
        /// 实例标识。
        #[arg(long)]
        id: String,
        /// 实例显示名称。
        #[arg(long)]
        name: String,
        /// Minecraft 版本号。
        #[arg(long)]
        mc_version: String,
        /// 模组加载器。
        #[arg(long, value_enum, default_value = "vanilla")]
        loader: Loader,
        /// 加载器版本号。
        #[arg(long, default_value = "")]
        loader_version: String,
    },
    /// 创建物理隔离测试副本。
    Clone {
        /// 源实例标识。
        instance_id: String,
    },
    /// 比较副本与正式实例的文件。
    Diff {
        /// 副本标识。
        clone_id: String,
    },
    /// 将副本变更应用到正式实例。
    Apply {
        /// 副本标识。
        clone_id: String,
        /// 明确允许覆盖正式实例中的冲突文件。
        #[arg(long)]
        force: bool,
    },
    /// 销毁闲置的隔离副本。
    Discard {
        /// 副本标识。
        clone_id: String,
    },
    /// 请求通过桌面审批删除实例。
    Delete {
        /// 实例标识。
        instance_id: String,
    },
}

impl Instance {
    /// 将实例快捷命令转换为通用调用。
    pub fn request(self) -> CallRequest {
        match self {
            Self::List => request("instance.list", json!({})),
            Self::Create {
                id,
                name,
                mc_version,
                loader,
                loader_version,
            } => request(
                "instance.create",
                json!({"id": id, "name": name, "mc_version": mc_version, "loader": loader, "loader_version": loader_version}),
            ),
            Self::Clone { instance_id } => {
                request("instance.clone", json!({"instance_id": instance_id}))
            }
            Self::Diff { clone_id } => {
                request("instance.diff_clone", json!({"clone_id": clone_id}))
            }
            Self::Apply { clone_id, force } => request(
                "instance.apply_clone",
                json!({"clone_id": clone_id, "force_overwrite_conflicts": force}),
            ),
            Self::Discard { clone_id } => {
                request("instance.discard_clone", json!({"clone_id": clone_id}))
            }
            Self::Delete { instance_id } => {
                request("instance.delete", json!({"instance_id": instance_id}))
            }
        }
    }
}

/// 正式存档快捷操作。
#[derive(Debug, Subcommand)]
pub enum Saves {
    /// 列出指定实例的存档。
    List {
        /// 实例标识。
        instance_id: String,
    },
    /// 备份指定存档。
    Backup {
        /// 实例标识。
        instance_id: String,
        /// 存档目录名。
        save_name: String,
    },
    /// 请求通过桌面审批删除存档。
    Delete {
        /// 实例标识。
        instance_id: String,
        /// 存档目录名。
        save_name: String,
    },
}

impl Saves {
    /// 将存档快捷命令转换为通用调用。
    pub fn request(self) -> CallRequest {
        match self {
            Self::List { instance_id } => {
                request("saves.list", json!({"instance_id": instance_id}))
            }
            Self::Backup {
                instance_id,
                save_name,
            } => request(
                "saves.backup",
                json!({"instance_id": instance_id, "save_name": save_name}),
            ),
            Self::Delete {
                instance_id,
                save_name,
            } => request(
                "saves.delete",
                json!({"instance_id": instance_id, "save_name": save_name}),
            ),
        }
    }
}

/// 翻译模组体检选项。
pub fn inspect(instance_id: String, compact: bool) -> CallRequest {
    request(
        "jar.inspect",
        json!({"instance_id": instance_id, "compact": compact}),
    )
}

/// 翻译日志尾部读取选项。
pub fn log(instance_id: String, run_id: String, tail_lines: usize) -> CallRequest {
    request(
        "log.read",
        json!({"instance_id": instance_id, "run_id": run_id, "tail_lines": tail_lines}),
    )
}

/// 翻译启动已安装游戏的选项。
pub fn launch(instance_id: String, force_multi_launch: bool) -> CallRequest {
    request(
        "mc.launch",
        json!({"instance_id": instance_id, "force_multi_launch": force_multi_launch}),
    )
}

/// 翻译停止运行选项。
pub fn stop(run_id: String) -> CallRequest {
    request("mc.stop", json!({"run_id": run_id}))
}

/// 翻译崩报分析或 ZIP 导出选项，将导出路径相对 CLI 当前目录解析。
pub fn crash(
    instance_id: String,
    run_id: Option<String>,
    export: Option<PathBuf>,
) -> DmcResult<CallRequest> {
    match export {
        Some(path) => {
            let path = std::path::absolute(path)?;
            let output = path
                .to_str()
                .ok_or_else(|| DmcError::invalid_params("ZIP 路径必须是 UTF-8。"))?;
            Ok(request(
                "crash.export_bundle",
                json!({"instance_id": instance_id, "run_id": run_id, "output_zip_path": output}),
            ))
        }
        None => Ok(request(
            "crash.analyze",
            json!({"instance_id": instance_id, "run_id": run_id}),
        )),
    }
}

/// 翻译聚合搜索或本地中文词典搜索选项。
pub fn search(query: String, local_only: bool, limit: usize) -> CallRequest {
    let command = if local_only {
        "content.search_zh"
    } else {
        "content.search"
    };
    request(command, json!({"query": query, "limit": limit}))
}

fn request(command: &str, params: Value) -> CallRequest {
    CallRequest {
        command: command.into(),
        params,
        confirm_token: None,
    }
}
