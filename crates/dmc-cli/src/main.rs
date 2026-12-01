//! `dmc` 命令行入口，解析参数并向标准输出写入单行 JSON（含可取消有界异步 SSE 输出循环）。
//!
//! Copyright (C) 2026 RbOH_OvO. Licensed under GPL-3.0-only with Section 7
//! Additional Terms (see `LICENSE` and `ADDITIONAL_TERMS.md`).

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

use clap::{error::ErrorKind, Parser, Subcommand};
use dmc_cli::{
    client::{resolve_paths, DmcClient},
    shortcuts,
};
use dmc_core::{export_command_schemas, CallRequest, DmcError, DmcResult, ErrorCode};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

mod auth;
mod stdout_io;

use stdout_io::{finish, stream_events_async};

#[derive(Debug, Parser)]
#[command(name = "dmc", version, about = "DeepMinecraft 命令行工具")]
struct Cli {
    #[arg(long, global = true, value_name = "PATH")]
    app_dir: Option<PathBuf>,
    #[arg(long, global = true, value_name = "PATH")]
    data_root: Option<PathBuf>,
    #[arg(long, global = true, value_name = "SEC")]
    timeout: Option<u64>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// 导出核心参数 Schema。
    Schema {
        #[arg(long)]
        command: Option<String>,
    },
    /// 用 JSON 参数调用核心指令。
    Call {
        command_id: String,
        #[arg(long, default_value = "{}")]
        json: String,
        #[arg(long)]
        confirm_token: Option<String>,
    },
    /// 查询版本、运行模式与能力。
    Status,
    /// 持续输出桌面事件，每帧一行。
    Events {
        #[arg(long)]
        topic: Option<String>,
    },
    /// 操作实例。
    #[command(subcommand)]
    Instance(shortcuts::Instance),
    /// 体检实例模组。
    Inspect {
        instance_id: String,
        #[arg(long)]
        compact: bool,
    },
    /// 读取运行日志的尾部。
    Log {
        run_id: String,
        #[arg(long)]
        instance: String,
        #[arg(long, default_value_t = 200)]
        tail: usize,
    },
    /// 启动已安装的游戏。
    Launch {
        instance_id: String,
        #[arg(long)]
        force: bool,
    },
    /// 停止指定运行。
    Stop { run_id: String },
    /// 分析崩溃或导出脱敏 ZIP。
    Crash {
        instance_id: String,
        #[arg(long)]
        run_id: Option<String>,
        #[arg(long)]
        export: Option<PathBuf>,
    },
    /// 按关键词搜索模组。
    Search {
        query: String,
        #[arg(long)]
        local_only: bool,
        #[arg(long, default_value_t = 10)]
        limit: usize,
    },
    /// 管理正式存档。
    #[command(subcommand)]
    Saves(shortcuts::Saves),
    /// 登录游戏账号。
    #[command(subcommand)]
    Auth(auth::Auth),
}

fn main() -> ExitCode {
    let untainted = AtomicBool::new(false);
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::DisplayHelp | ErrorKind::DisplayVersion
            ) =>
        {
            eprint!("{error}");
            return ExitCode::SUCCESS;
        }
        Err(_) => {
            return finish(
                Err(DmcError::invalid_params(
                    "命令行参数无效，请查看 dmc --help。",
                )),
                false,
                &untainted,
            )
        }
    };
    execute(cli)
}

// Help, version and argument errors are synchronous and need no worker threads.
#[tokio::main]
async fn execute(cli: Cli) -> ExitCode {
    let is_events = matches!(cli.command, Command::Events { .. });
    let timeout = cli.timeout;
    let cancel = CancellationToken::new();
    let stdout_tainted = Arc::new(AtomicBool::new(false));
    let work = run(cli, cancel.clone(), Arc::clone(&stdout_tainted));
    tokio::pin!(work);
    let reason = tokio::select! {
        result = &mut work => return finish(result, false, &stdout_tainted),
        signal = tokio::signal::ctrl_c() => match signal {
            Ok(()) => DmcError::cancelled("已收到 Ctrl+C。"),
            Err(_) => DmcError::internal("无法监听 Ctrl+C。"),
        },
        () = deadline(timeout) => DmcError::cancelled("命令行等待超时。"),
    };
    cancel.cancel();
    // 离线写入可能已经进入事务提交阶段，等待其结束再释放应用锁；SSE 流在取消后快速排空或中止。
    match work.await {
        Err(error) if error.code == ErrorCode::Cancelled => {
            finish(Err(reason), is_events, &stdout_tainted)
        }
        result => finish(result, is_events, &stdout_tainted),
    }
}

async fn deadline(timeout: Option<u64>) {
    match timeout {
        Some(seconds) => tokio::time::sleep(Duration::from_secs(seconds)).await,
        None => std::future::pending().await,
    }
}

async fn run(
    cli: Cli,
    cancel: CancellationToken,
    stdout_tainted: Arc<AtomicBool>,
) -> DmcResult<Option<Value>> {
    // 仅在参数校验通过后探测端点，离线 schema 导出无需连接。
    let connect = async {
        let verify_root = cli.data_root.is_some() || std::env::var_os("DMC_DATA_ROOT").is_some();
        let paths = resolve_paths(cli.app_dir, cli.data_root)?;
        DmcClient::connect_for_root(paths, verify_root, &cancel).await
    };
    match cli.command {
        Command::Schema { command } => {
            let schemas = export_command_schemas(command.as_deref())?;
            Ok(Some(Value::Object(schemas.into_iter().collect())))
        }
        Command::Status => connect.await?.status(cancel).await.map(Some),
        Command::Auth(command) => command.run(&connect.await?, cancel).await.map(Some),
        Command::Events { topic } => {
            stream_events_async(&connect.await?, topic.as_deref(), &cancel, &stdout_tainted)
                .await?;
            Ok(None)
        }
        command => {
            let request = command.into_request()?;
            connect.await?.call(request, cancel).await.map(Some)
        }
    }
}

impl Command {
    fn into_request(self) -> DmcResult<CallRequest> {
        Ok(match self {
            Self::Call {
                command_id,
                json,
                confirm_token,
            } => {
                let params: Value = serde_json::from_str(&json)
                    .map_err(|_| DmcError::invalid_params("--json 必须是合法 JSON。"))?;
                if !params.is_object() {
                    return Err(DmcError::invalid_params("--json 必须是 JSON 对象。"));
                }
                CallRequest {
                    command: command_id,
                    params,
                    confirm_token,
                }
            }
            Self::Instance(command) => command.request(),
            Self::Inspect {
                instance_id,
                compact,
            } => shortcuts::inspect(instance_id, compact),
            Self::Log {
                run_id,
                instance,
                tail,
            } => shortcuts::log(instance, run_id, tail),
            Self::Launch { instance_id, force } => shortcuts::launch(instance_id, force),
            Self::Stop { run_id } => shortcuts::stop(run_id),
            Self::Crash {
                instance_id,
                run_id,
                export,
            } => shortcuts::crash(instance_id, run_id, export)?,
            Self::Search {
                query,
                local_only,
                limit,
            } => shortcuts::search(query, local_only, limit),
            Self::Saves(command) => command.request(),
            Self::Schema { .. } | Self::Status | Self::Events { .. } | Self::Auth(_) => {
                unreachable!()
            }
        })
    }
}
