//! `dmc` 命令行入口，解析参数并向标准输出写入单行 JSON。

use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use clap::{error::ErrorKind, Parser, Subcommand};
use dmc_cli::{
    client::{resolve_paths, DmcClient},
    shortcuts,
};
use dmc_core::{export_command_schemas, CallRequest, CallResponse, DmcError, DmcResult, ErrorCode};
use serde::Serialize;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

mod auth;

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

#[tokio::main]
async fn main() -> ExitCode {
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
            return finish(Err(DmcError::invalid_params(
                "命令行参数无效，请查看 dmc --help。",
            )))
        }
    };
    let timeout = cli.timeout;
    let cancel = CancellationToken::new();
    let work = run(cli, cancel.clone());
    tokio::pin!(work);
    let reason = tokio::select! {
        result = &mut work => return finish(result),
        signal = tokio::signal::ctrl_c() => match signal {
            Ok(()) => DmcError::cancelled("已收到 Ctrl+C。"),
            Err(_) => DmcError::internal("无法监听 Ctrl+C。"),
        },
        () = deadline(timeout) => DmcError::cancelled("命令行等待超时。"),
    };
    cancel.cancel();
    // 离线写入可能已经进入事务提交阶段，等待其结束再释放应用锁。
    match work.await {
        Err(error) if error.code == ErrorCode::Cancelled => finish(Err(reason)),
        result => finish(result),
    }
}

async fn deadline(timeout: Option<u64>) {
    match timeout {
        Some(seconds) => tokio::time::sleep(Duration::from_secs(seconds)).await,
        None => std::future::pending().await,
    }
}

async fn run(cli: Cli, cancel: CancellationToken) -> DmcResult<Option<Value>> {
    // 参数错误在任何文件初始化或网络探测之前报告。
    let operation = match cli.command {
        Command::Schema { command } => {
            return Ok(Some(serde_json::to_value(export_command_schemas(
                command.as_deref(),
            )?)?))
        }
        Command::Status => Operation::Status,
        Command::Events { topic } => Operation::Events(topic),
        Command::Auth(command) => Operation::Auth(command),
        command => Operation::Call(command.into_request()?),
    };
    let paths = resolve_paths(cli.app_dir, cli.data_root)?;
    let client = DmcClient::connect(paths, &cancel).await?;
    match operation {
        Operation::Call(request) => client.call(request, cancel).await.map(Some),
        Operation::Auth(command) => command.run(&client, cancel).await.map(Some),
        Operation::Status => client.status(cancel).await.map(Some),
        Operation::Events(topics) => {
            client
                .events(topics.as_deref(), &cancel, |frame| write_json(&frame))
                .await?;
            Ok(None)
        }
    }
}

enum Operation {
    Call(CallRequest),
    Auth(auth::Auth),
    Status,
    Events(Option<String>),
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

fn finish(result: DmcResult<Option<Value>>) -> ExitCode {
    let (response, code) = match result {
        Ok(None) => return ExitCode::SUCCESS,
        Ok(Some(value)) => (CallResponse::success(value), 0),
        Err(error) => {
            let code = error.exit_code() as u8;
            (CallResponse::failure(error), code)
        }
    };
    match write_json(&response) {
        Ok(()) => ExitCode::from(code),
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn write_json(value: &impl Serialize) -> DmcResult<()> {
    let mut line = serde_json::to_vec(value)?;
    line.push(b'\n');
    let mut stdout = io::stdout().lock();
    stdout.write_all(&line)?;
    stdout.flush()?;
    Ok(())
}
