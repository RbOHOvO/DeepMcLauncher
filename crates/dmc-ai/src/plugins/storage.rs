//! 插件清单原子持久化（`<AppDir>/ai_plugins.json`）与来源绑定的加密凭据箱读写（`INV-04`）。

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::LazyLock;

use dmc_core::security::Redactor;
use dmc_core::{AppCore, DmcError, DmcResult};
use tokio::sync::Mutex;
use ulid::Ulid;

use super::{McpServerRecord, McpTransport, PluginsFileState};

const PLUGINS_FILENAME: &str = "ai_plugins.json";
const MAX_PLUGINS_FILE_BYTES: u64 = 4 * 1024 * 1024;

/// 串行化插件清单与加密凭据箱的写操作，防止并发覆盖。
pub(crate) static PLUGIN_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

fn plugins_path(core: &AppCore) -> DmcResult<PathBuf> {
    Ok(core.paths()?.app_dir.join(PLUGINS_FILENAME))
}

/// 从 `<AppDir>/ai_plugins.json` 读取插件清单；不存在时返回空状态。
pub(crate) fn load_state(core: &AppCore) -> DmcResult<PluginsFileState> {
    let path = plugins_path(core)?;
    let file = match File::open(&path) {
        Ok(f) => f,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(PluginsFileState::default());
        }
        Err(err) => return Err(err.into()),
    };
    let initial_len = file.metadata()?.len();
    if initial_len > MAX_PLUGINS_FILE_BYTES {
        return Err(DmcError::invalid_params("插件配置文件过大，拒绝读取。"));
    }
    let cap = usize::try_from(initial_len).unwrap_or(0).saturating_add(1);
    let mut bytes = Vec::with_capacity(cap);
    file.take(MAX_PLUGINS_FILE_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if (bytes.len() as u64) > MAX_PLUGINS_FILE_BYTES {
        return Err(DmcError::invalid_params("插件配置文件过大，拒绝读取。"));
    }
    if bytes.trim_ascii().is_empty() {
        return Ok(PluginsFileState::default());
    }
    let state: PluginsFileState = serde_json::from_slice(&bytes)
        .map_err(|err| DmcError::internal(format!("解析 ai_plugins.json 失败：{err}")))?;
    Ok(state)
}

/// 在阻塞线程池中读取 `<AppDir>/ai_plugins.json`，避免阻塞异步运行时。
pub(crate) async fn load_state_async(core: &AppCore) -> DmcResult<PluginsFileState> {
    let core = core.clone();
    crate::blocking::run(move || load_state(&core)).await
}

/// 原子写入 `<AppDir>/ai_plugins.json`（临时文件 + `sync_all` + 原子重命名）。
pub(crate) fn save_state(core: &AppCore, state: &PluginsFileState) -> DmcResult<()> {
    for server in &state.mcp_servers {
        super::bind::validate_plaintext_transport(&server.transport)?;
    }
    let path = plugins_path(core)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!("json.tmp.{}", Ulid::new()));
    let bytes = serde_json::to_vec_pretty(state)?;
    if bytes.len() as u64 > MAX_PLUGINS_FILE_BYTES {
        return Err(DmcError::invalid_params(
            "插件清单序列化后超过 4 MiB，已保留当前配置。",
        ));
    }
    let write_res = (|| -> std::io::Result<()> {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&tmp)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(err.into());
    }
    if let Err(err) = fs::rename(&tmp, &path) {
        let _ = fs::remove_file(&tmp);
        return Err(err.into());
    }
    #[cfg(unix)]
    File::open(path.parent().expect("manifest directory"))?.sync_all()?;
    Ok(())
}

/// 在阻塞线程池中原子写入 `<AppDir>/ai_plugins.json`，避免阻塞异步运行时。
pub(crate) async fn save_state_async(
    core: &AppCore,
    state: PluginsFileState,
    guard: tokio::sync::MutexGuard<'static, ()>,
) -> DmcResult<()> {
    let core = core.clone();
    crate::blocking::run(move || {
        let _guard = guard;
        save_state(&core, &state)
    })
    .await
}

/// 从加密凭据箱同时读取指定 MCP 服务器的敏感条目及其绑定的规范化目的地指纹。
pub(crate) fn load_mcp_secrets_with_binding(
    core: &AppCore,
    key: &str,
) -> DmcResult<(BTreeMap<String, String>, Option<String>)> {
    let binding_key = format!("{key}:binding");
    let entries = core.vault()?.get_many([key, binding_key.as_str()])?;
    let Some(secret) = entries.get(key) else {
        return Ok((BTreeMap::new(), None));
    };
    let parsed: BTreeMap<String, String> = serde_json::from_str(secret.expose_secret())
        .map_err(|err| DmcError::internal(format!("解析 MCP 加密凭据失败：{err}")))?;
    let binding = entries
        .get(&binding_key)
        .map(|s| s.expose_secret().to_owned())
        .filter(|s| !s.is_empty());
    Ok((parsed, binding))
}

/// Preserve common non-secret environment switches when the output will be used
/// as a protocol schema. All configured values are sensitive in tools/call payloads.
pub(crate) fn metadata_secret_filter(
    secrets: &BTreeMap<String, String>,
) -> DmcResult<Option<Redactor>> {
    service_secret_filter(
        secrets
            .iter()
            .filter(|(key, value)| key_looks_secret(key) || !is_trivial_env_value(value.trim()))
            .map(|(_, value)| value),
    )
}

/// Build one service-local, longest-match dictionary, including bearer substrings
/// and short values that cannot safely be registered in the global redactor.
pub(crate) fn service_secret_filter<'a>(
    values: impl Iterator<Item = &'a String>,
) -> DmcResult<Option<Redactor>> {
    let mut entries = Vec::new();
    for value in values {
        let value = value.trim();
        if !value.is_empty() {
            entries.push(("mcp_secret", value));
        }
        if let Some(token) = value
            .get(..7)
            .filter(|s| s.eq_ignore_ascii_case("bearer "))
            .map(|_| value[7..].trim())
            .filter(|s| !s.is_empty())
        {
            entries.push(("token", token));
        }
    }
    if entries.is_empty() {
        return Ok(None);
    }
    let filter = Redactor::with_home("");
    filter.try_register_batch(&entries)?;
    Ok(Some(filter))
}

/// 旧清单可能把服务回显的凭据夹在 Schema 中。冷启动一次解密全部相关条目，恢复长秘密
/// 词典与服务专用的短口令过滤器。未配置凭据时不访问凭据箱。
pub(super) fn manifest_secret_filters(
    core: &AppCore,
    servers: &[McpServerRecord],
) -> DmcResult<BTreeMap<String, Redactor>> {
    let mut filters = BTreeMap::new();
    let keys: Vec<_> = servers
        .iter()
        .filter(|server| match &server.transport {
            McpTransport::Stdio { env_keys, .. } => !env_keys.is_empty(),
            McpTransport::Http { header_keys, .. } => !header_keys.is_empty(),
        })
        .map(|server| (&server.id, super::credentials::key(server)))
        .collect();
    if keys.is_empty() {
        return Ok(filters);
    }
    let entries = core.vault()?.get_many(keys.iter().map(|(_, key)| key))?;
    for (id, key) in keys {
        let Some(secret) = entries.get(&key) else {
            continue;
        };
        let values = serde_json::from_str(secret.expose_secret())
            .map_err(|_| DmcError::internal("无法解析 MCP 凭据，无法安全生成会话封面。"))?;
        register_secrets_in_redactor(core.redactor(), &values);
        if let Some(filter) = metadata_secret_filter(&values)? {
            filters.insert(id.clone(), filter);
        }
    }
    Ok(filters)
}

/// 在阻塞线程池中解密读取指定 MCP 服务器的敏感凭据及目的地绑定。
pub(crate) async fn load_mcp_secrets_with_binding_async(
    core: &AppCore,
    key: String,
) -> DmcResult<(BTreeMap<String, String>, Option<String>)> {
    let core = core.clone();
    crate::blocking::run(move || load_mcp_secrets_with_binding(&core, &key)).await
}

/// 将已加载的敏感值注册进 5 出口脱敏器，杜绝任何明文进入日志/产物/LLM/崩报（`INV-04`），
/// 同时跳过短词或常规配置开关（如 `true`/`info`/`read`/`json`）避免污染全局协议字段脱敏。
pub(crate) fn register_secrets_in_redactor(
    redactor: &Redactor,
    secrets: &BTreeMap<String, String>,
) {
    let mut entries = Vec::new();
    for (key, value) in secrets {
        let trimmed = value.trim();
        if should_register_secret_value(key, trimmed) {
            entries.push(("mcp_secret", trimmed));
        }
        if trimmed.len() > 7 && trimmed.as_bytes()[..7].eq_ignore_ascii_case(b"bearer ") {
            let token = trimmed[7..].trim();
            if !is_trivial_env_value(token) && token.len() >= 8 {
                entries.push(("token", token));
            }
        }
    }
    redactor.register_batch(&entries);
}

fn is_trivial_env_value(value: &str) -> bool {
    matches!(
        value.to_ascii_lowercase().as_str(),
        "true"
            | "false"
            | "yes"
            | "no"
            | "on"
            | "off"
            | "null"
            | "none"
            | "info"
            | "debug"
            | "warn"
            | "error"
            | "trace"
            | "read"
            | "write"
            | "readonly"
            | "read_only"
            | "json"
            | "text"
            | "utf8"
            | "utf-8"
            | "object"
            | "string"
            | "number"
            | "boolean"
            | "array"
            | "auto"
            | "default"
            | "localhost"
            | "127.0.0.1"
    )
}

fn key_looks_secret(key: &str) -> bool {
    let upper = key.to_ascii_uppercase();
    [
        "KEY", "TOKEN", "SECRET", "PASS", "AUTH", "CRED", "BEARER", "COOKIE",
    ]
    .iter()
    .any(|marker| upper.contains(marker))
}

fn should_register_secret_value(key: &str, value: &str) -> bool {
    if is_trivial_env_value(value) {
        return false;
    }
    value.len() >= 12 || (key_looks_secret(key) && value.len() >= 8)
}
