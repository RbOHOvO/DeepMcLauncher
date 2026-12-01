//! 本地子进程 Stdio JSON-RPC 2.0 MCP 传输实现（全流程截止时间、取消监听与扩容前 2 MiB 限长）。

use std::collections::BTreeMap;
use std::process::Stdio;
use std::time::Duration;

use dmc_core::{DmcError, DmcResult};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::MutexGuard;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::discovery::{self, Probe, WireBudget};
use super::mcp_proto::{
    extract_rpc_result, init_payload, initialized_notification, is_matching_rpc_response,
    tools_call_payload, MAX_MCP_BODY_BYTES, MCP_TIMEOUT_SECS,
};
use super::process_tree::ProcessTree;

#[cfg(any(windows, test))]
#[path = "mcp_stdio_windows.rs"]
mod windows;

/// 通过 Stdio 子进程执行 `initialize` + `tools/list`。
pub(super) async fn probe_stdio(
    command: &str,
    args: &[String],
    secrets: &BTreeMap<String, String>,
    cancel: &CancellationToken,
) -> DmcResult<Probe> {
    let (tree, mut conn, init) = initialize(command, args, secrets, cancel, None).await?;
    let result = discovery::collect(&mut conn).await;
    drop(conn);
    tree.shutdown().await?;
    Ok(discovery::report(init, result?))
}

/// 通过 Stdio 子进程执行 `initialize` + `tools/call`。
pub(super) async fn call_stdio(
    command: &str,
    args: &[String],
    secrets: &BTreeMap<String, String>,
    tool_name: &str,
    arguments: &Value,
    cancel: &CancellationToken,
    grant: Option<MutexGuard<'_, ()>>,
) -> DmcResult<Value> {
    let (tree, mut conn, _) = initialize(command, args, secrets, cancel, grant).await?;
    let result = conn
        .rpc(
            tools_call_payload(2, tool_name, arguments),
            2,
            &mut WireBudget::default(),
        )
        .await;
    drop(conn);
    tree.shutdown().await?;
    result
}

/// 外部可执行程序能读取自己的完整环境。必须先清空继承链，避免启动器的 AI Key、
/// 微软登录参数或带账密的代理配置流入第三方 MCP。PATH 等启动必需项按原始 OS 字串复制。
fn build_minimal_stdio_env(cmd: &mut Command, secrets: &BTreeMap<String, String>) {
    const COMMON: &[&str] = &[
        "PATH", "LANG", "LC_ALL", "LC_CTYPE", "TMPDIR", "TEMP", "TMP", "TZ",
    ];
    #[cfg(unix)]
    const PLATFORM: &[&str] = &[
        "HOME",
        "USER",
        "LOGNAME",
        "XDG_CONFIG_HOME",
        "XDG_CACHE_HOME",
        "XDG_DATA_HOME",
        "SSL_CERT_FILE",
        "SSL_CERT_DIR",
    ];
    #[cfg(windows)]
    const PLATFORM: &[&str] = &[
        "SYSTEMROOT",
        "WINDIR",
        "COMSPEC",
        "USERPROFILE",
        "HOMEDRIVE",
        "HOMEPATH",
        "APPDATA",
        "LOCALAPPDATA",
        "PATHEXT",
        "PROGRAMFILES",
        "SYSTEMDRIVE",
    ];
    #[cfg(not(any(unix, windows)))]
    const PLATFORM: &[&str] = &[];

    cmd.env_clear();
    for &key in COMMON.iter().chain(PLATFORM) {
        if let Some(value) = std::env::var_os(key) {
            cmd.env(key, value);
        }
    }
    // 用户在当前 MCP 凭据箱内显式设置的环境优先，既可补充变量，也可覆盖系统默认值。
    cmd.envs(secrets);
}

struct Connection<'a> {
    stdin: tokio::process::ChildStdin,
    reader: BufReader<tokio::process::ChildStdout>,
    cancel: &'a CancellationToken,
    deadline: Instant,
}
impl Connection<'_> {
    async fn rpc(&mut self, request: Value, id: u64, budget: &mut WireBudget) -> DmcResult<Value> {
        write_stdio_json(&mut self.stdin, &request, self.deadline, self.cancel).await?;
        read_stdio_rpc(&mut self.reader, id, self.deadline, self.cancel, budget).await
    }
}

#[async_trait::async_trait]
impl discovery::ListTransport for Connection<'_> {
    fn deadline(&self) -> Instant {
        self.deadline
    }
    async fn page(&mut self, request: Value, id: u64, budget: &mut WireBudget) -> DmcResult<Value> {
        self.rpc(request, id, budget).await
    }
}

async fn initialize<'a>(
    command: &str,
    args: &[String],
    secrets: &BTreeMap<String, String>,
    cancel: &'a CancellationToken,
    grant: Option<MutexGuard<'_, ()>>,
) -> DmcResult<(ProcessTree, Connection<'a>, Value)> {
    let deadline = Instant::now() + Duration::from_secs(MCP_TIMEOUT_SECS);
    #[cfg(windows)]
    let mut cmd = Command::new(windows::resolve(command, secrets));
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    #[cfg(not(windows))]
    let mut cmd = Command::new(command);
    build_minimal_stdio_env(&mut cmd, secrets);
    cmd.args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    if cancel.is_cancelled() {
        return Err(DmcError::cancelled("MCP 调用已取消。"));
    }
    // 已授权的工具持有配置锁直到 spawn 返回。撤权若先提交，门禁拒绝创建进程；
    // 若进程先启动，立即释放锁，慢速握手和工具响应不会阻塞玩家之后的撤权。
    let mut tree = ProcessTree::spawn(&mut cmd)?;
    drop(grant);
    let result = async {
        let child = tree.child();
        let mut conn = Connection {
            stdin: child
                .stdin
                .take()
                .ok_or_else(|| DmcError::internal("缺少 MCP stdin"))?,
            reader: BufReader::new(
                child
                    .stdout
                    .take()
                    .ok_or_else(|| DmcError::internal("缺少 MCP stdout"))?,
            ),
            cancel,
            deadline,
        };
        let init = conn
            .rpc(init_payload(1), 1, &mut WireBudget::default())
            .await?;
        write_stdio_json(
            &mut conn.stdin,
            &initialized_notification(),
            conn.deadline,
            cancel,
        )
        .await?;
        Ok((conn, init))
    }
    .await;
    match result {
        Ok((conn, init)) => Ok((tree, conn, init)),
        Err(err) => {
            tree.shutdown().await?;
            Err(err)
        }
    }
}

async fn write_stdio_json(
    stdin: &mut tokio::process::ChildStdin,
    payload: &Value,
    deadline: Instant,
    cancel: &CancellationToken,
) -> DmcResult<()> {
    if cancel.is_cancelled() {
        return Err(DmcError::cancelled("已取消 MCP 子进程调用。"));
    }
    if Instant::now() >= deadline {
        return Err(DmcError::internal("写入 MCP Stdio 请求超时。"));
    }
    let mut line = serde_json::to_vec(payload)?;
    if line.len() >= MAX_MCP_BODY_BYTES {
        return Err(DmcError::invalid_params(
            "MCP Stdio 请求体积超过 2 MiB 上限。",
        ));
    }
    line.push(b'\n');
    let write_and_flush = async {
        stdin
            .write_all(&line)
            .await
            .map_err(|err| DmcError::internal(format!("写入 MCP 标准输入失败：{err}")))?;
        stdin
            .flush()
            .await
            .map_err(|err| DmcError::internal(format!("刷新 MCP 标准输入失败：{err}")))
    };
    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(DmcError::cancelled("已取消 MCP 子进程调用。")),
        res = tokio::time::timeout_at(deadline, write_and_flush) => {
            res.map_err(|_| DmcError::internal("写入 MCP Stdio 请求超时。"))?
        }
    }
}

async fn read_stdio_rpc(
    reader: &mut BufReader<tokio::process::ChildStdout>,
    expected_id: u64,
    deadline: Instant,
    cancel: &CancellationToken,
    budget: &mut WireBudget,
) -> DmcResult<Value> {
    let mut line = Vec::new();
    loop {
        let read_len = read_bounded_line(reader, &mut line, deadline, cancel, budget).await?;
        if read_len == 0 {
            return Err(DmcError::internal("MCP 子进程提前关闭了输出流。"));
        }
        let trimmed = line.trim_ascii();
        if trimmed.is_empty() || !trimmed.starts_with(b"{") {
            continue;
        }
        let Ok(frame) = serde_json::from_slice::<Value>(trimmed) else {
            continue;
        };
        if is_matching_rpc_response(&frame, expected_id) {
            return extract_rpc_result(frame, expected_id);
        }
    }
}

async fn read_bounded_line(
    reader: &mut BufReader<tokio::process::ChildStdout>,
    buf: &mut Vec<u8>,
    deadline: Instant,
    cancel: &CancellationToken,
    budget: &mut WireBudget,
) -> DmcResult<usize> {
    buf.clear();
    loop {
        let chunk = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(DmcError::cancelled("已取消 MCP 子进程调用。")),
            res = tokio::time::timeout_at(deadline, reader.fill_buf()) => {
                res.map_err(|_| DmcError::internal("MCP Stdio 响应超时。"))?
                   .map_err(|err| DmcError::internal(format!("读取 MCP Stdio 输出失败：{err}")))?
            }
        };
        if chunk.is_empty() {
            return Ok(buf.len());
        }
        if let Some(nl_pos) = chunk.iter().position(|&b| b == b'\n') {
            let take_len = nl_pos + 1;
            budget.charge(take_len)?;
            buf.extend_from_slice(&chunk[..take_len]);
            reader.consume(take_len);
            return Ok(buf.len());
        }
        budget.charge(chunk.len())?;
        let len = chunk.len();
        buf.extend_from_slice(chunk);
        reader.consume(len);
    }
}

#[cfg(test)]
#[path = "mcp_stdio_env_tests.rs"]
mod env_tests;
