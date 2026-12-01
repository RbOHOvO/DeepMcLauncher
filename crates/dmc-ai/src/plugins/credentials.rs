//! Bind MCP vault entries to a manifest revision and recover interrupted credential publications.

use super::{load_state, save_state, McpServerRecord, PluginsFileState};
use dmc_core::security::VaultOp;
use dmc_core::{AppCore, DmcResult, RedactedSecret};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

const PENDING: &str = "ai:mcp_pending_credentials";

pub(crate) fn key(server: &McpServerRecord) -> String {
    if server.versioned_credentials {
        format!("mcp_secret:{}:{}", server.id, server.config_rev)
    } else {
        format!("mcp_secret:{}", server.id)
    }
}

#[derive(Serialize, Deserialize)]
struct Pending {
    id: String,
    previous: Option<String>,
    staged: Option<String>,
}

pub(crate) fn recover(core: &AppCore) -> DmcResult<()> {
    let db = core.db()?;
    let Some(raw) = db.get(PENDING)? else {
        return Ok(());
    };
    let pending: Pending = serde_json::from_str(&raw)?;
    // Cleanup entries may refer only to this validated server's credential namespace.
    let prefix = format!("mcp_secret:{}", super::validate_plugin_id(&pending.id)?);
    for candidate in pending.previous.iter().chain(&pending.staged) {
        if candidate != &prefix
            && !candidate
                .strip_prefix(&prefix)
                .and_then(|suffix| suffix.strip_prefix(':'))
                .is_some_and(|rev| rev.parse::<u64>().is_ok())
        {
            return Err(dmc_core::DmcError::invalid_params(
                "无效的 MCP 凭据清理记录。",
            ));
        }
    }
    // Stabilize the manifest rename before discarding the former credential.
    #[cfg(unix)]
    std::fs::File::open(&core.paths()?.app_dir)?.sync_all()?;
    let live = load_state(core)?
        .mcp_servers
        .into_iter()
        .find(|r| r.id == pending.id)
        .map(|r| key(&r));
    let ops: Vec<_> = pending
        .previous
        .iter()
        .chain(&pending.staged)
        .filter(|candidate| Some(*candidate) != live.as_ref())
        .flat_map(|key| {
            [
                VaultOp::remove(key),
                VaultOp::remove(format!("{key}:binding")),
            ]
        })
        .collect();
    if !ops.is_empty() {
        core.vault()?.update_batch(&ops)?;
    }
    db.consume_once(PENDING)?;
    Ok(())
}

/// Called under PLUGIN_LOCK. The live manifest selects the only usable key even on a crash.
pub(crate) fn publish(
    core: &AppCore,
    state: &PluginsFileState,
    id: &str,
    previous: Option<String>,
    secrets: &BTreeMap<String, String>,
    binding: &str,
) -> DmcResult<()> {
    recover(core)?;
    let staged = state.mcp_servers.iter().find(|r| r.id == id).map(key);
    if previous == staged {
        return save_state(core, state);
    }
    let pending = Pending {
        id: id.to_owned(),
        previous,
        staged,
    };
    core.db()?
        .set_with_ttl(PENDING, &serde_json::to_string(&pending)?, None)?;
    let write = (|| {
        if let Some(key) = &pending.staged {
            if !secrets.is_empty() {
                core.vault()?.update_batch(&[
                    VaultOp::set_tagged(
                        key,
                        RedactedSecret::new(serde_json::to_string(secrets)?),
                        "mcp_secret",
                    ),
                    VaultOp::set(format!("{key}:binding"), RedactedSecret::new(binding)),
                ])?;
                super::register_secrets_in_redactor(core.redactor(), secrets);
            }
        }
        save_state(core, state)
    })();
    recover(core)?;
    write
}

pub(crate) fn retry_at_startup(core: &std::sync::Arc<AppCore>) {
    if !core
        .db()
        .and_then(|db| db.get(PENDING))
        .is_ok_and(|entry| entry.is_some())
    {
        return;
    }
    let core = core.clone();
    // Startup can be called from a Tokio worker or a synchronous host.
    std::thread::spawn(move || {
        let _guard = super::PLUGIN_LOCK.blocking_lock();
        if let Err(error) = recover(&core) {
            tracing::warn!(code = ?error.code, "MCP 凭据清理将在下次配置提交时重试");
        }
    });
}
