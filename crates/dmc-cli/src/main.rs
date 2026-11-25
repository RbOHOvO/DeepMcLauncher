//! Lightweight `dmc` CLI (M1 skeleton; full online HTTP + offline `dmc-core` dual mode in M2).

use std::process::ExitCode;

use clap::{Parser, Subcommand};
use dmc_core::{AppCore, CallResponse, DmcError, ErrorCode};

#[derive(Debug, Parser)]
#[command(
    name = "dmc",
    version,
    about = "DeepMinecraft CLI (JSON-only stdout for scripts and external agents)"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Export deterministic JSON Schema for core commands
    Schema {
        #[arg(long)]
        command: Option<String>,
    },
    /// Invoke any command by id with JSON parameters
    Call {
        command_id: String,
        #[arg(long, default_value = "{}")]
        json: String,
        #[arg(long)]
        confirm_token: Option<String>,
        #[arg(long)]
        timeout: Option<u64>,
    },
    /// Inspect runtime version and active capabilities
    Status,
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();

    let outcome = match cli.command {
        Commands::Status => {
            let core = AppCore::with_defaults();
            let caps = core.capabilities_snapshot().await;
            let payload = serde_json::json!({
                "version": env!("CARGO_PKG_VERSION"),
                "mode": "skeleton",
                "capabilities": caps,
            });
            Ok(payload)
        }
        Commands::Schema { command } => {
            let payload = serde_json::json!({
                "filter": command,
                "commands": serde_json::Map::new(),
            });
            Ok(payload)
        }
        Commands::Call {
            command_id,
            json,
            confirm_token: _,
            timeout: _,
        } => match serde_json::from_str::<serde_json::Value>(&json) {
            Ok(_) => Err(DmcError::new(
                ErrorCode::NotFound,
                format!("command '{command_id}' is not wired yet in M1 CLI skeleton"),
            )
            .with_hint("Full dual-mode `dmc call` lands in M2.")),
            Err(err) => Err(DmcError::invalid_params(format!("invalid --json: {err}"))),
        },
    };

    match outcome {
        Ok(result) => {
            let resp = CallResponse::success(result);
            println!(
                "{}",
                serde_json::to_string(&resp).unwrap_or_else(|_| "{\"ok\":true}".to_string())
            );
            ExitCode::SUCCESS
        }
        Err(err) => {
            let code = err.exit_code() as u8;
            let resp = CallResponse::failure(err);
            println!(
                "{}",
                serde_json::to_string(&resp).unwrap_or_else(|_| "{\"ok\":false}".to_string())
            );
            ExitCode::from(code)
        }
    }
}
