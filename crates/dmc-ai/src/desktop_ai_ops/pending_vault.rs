//! 持久化模型档案遗留凭据的删除队列，并在桌面启动时重试。

use std::collections::BTreeSet;
use std::sync::Arc;

use dmc_core::security::VaultOp;
use dmc_core::storage::ConfigStore;
use dmc_core::{AppConfig, AppCore, DmcResult};
use tokio::sync::Mutex;

use crate::profile_credentials::origin_key;

const QUEUE: &str = "ai:pending_vault_deletes";

/// 串行化档案提交与同一进程内所有桌面桥接的凭据清理。
pub(super) static PROFILE_LOCK: Mutex<()> = Mutex::const_new(());

/// 桌面启动后重试遗留删除，启动失败时保留持久队列。
pub(crate) fn retry_at_startup(core: &Arc<AppCore>) {
    crate::plugins::credentials::retry_at_startup(core);
    if !core
        .db()
        .and_then(|db| db.get(QUEUE))
        .is_ok_and(|entry| entry.is_some())
    {
        return;
    }
    let core = Arc::clone(core);
    let retry = async move {
        let _guard = PROFILE_LOCK.lock().await;
        if let Err(error) = drain_pending_vault_deletes(&core).await {
            tracing::warn!(code = ?error.code, "模型凭据删除重试未完成");
        }
    };
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn(retry);
    } else {
        std::thread::spawn(move || {
            if let Ok(runtime) = tokio::runtime::Builder::new_current_thread().build() {
                runtime.block_on(retry);
            }
        });
    }
}

/// 在修改持久配置前登记凭据及其来源记录。调用方持有档案锁。
pub(super) fn enqueue_profile_key(core: &AppCore, key: &str) -> DmcResult<()> {
    if !key.is_empty() {
        let mut pending = read_queue(core)?;
        pending.extend([key.to_owned(), origin_key(key)]);
        write_queue(core, &pending)?;
    }
    Ok(())
}

/// 仅清除配置未引用的凭据，并结清当前队列。调用方持有档案锁。
pub(super) async fn drain_pending_vault_deletes(core: &AppCore) -> DmcResult<()> {
    let mut pending = read_queue(core)?;
    if pending.is_empty() {
        return Ok(());
    }
    let current = core.config_snapshot().await;
    // 写后目录刷盘报错时，磁盘上的配置可能已生效。两份配置的引用都应保留。
    let persisted = ConfigStore::new(&core.paths()?.app_dir)
        .load_async()
        .await?;
    let unused = pending.extract_if(.., |key| !in_use(&current, key) && !in_use(&persisted, key));
    let ops: Vec<_> = unused.map(VaultOp::remove).collect();
    if !ops.is_empty() {
        core.vault()?.update_batch_async(ops).await?;
    }
    // 引用一致时可结清登记；不一致留到配置同步或重启后再处理。
    pending.retain(|key| in_use(&current, key) != in_use(&persisted, key));
    write_queue(core, &pending)
}

fn in_use(cfg: &AppConfig, key: &str) -> bool {
    cfg.ai_profiles.iter().any(|profile| {
        profile.cred_key == key
            || (!profile.cred_key.is_empty() && origin_key(&profile.cred_key) == key)
    }) || cfg
        .accounts
        .iter()
        .any(|account| account.cred_key.as_deref() == Some(key))
        || cfg.network.proxy_cred_key.as_deref() == Some(key)
}

fn read_queue(core: &AppCore) -> DmcResult<BTreeSet<String>> {
    match core.db()?.get(QUEUE)? {
        Some(json) => Ok(serde_json::from_str(&json)?),
        None => Ok(BTreeSet::new()),
    }
}

fn write_queue(core: &AppCore, pending: &BTreeSet<String>) -> DmcResult<()> {
    let db = core.db()?;
    if pending.is_empty() {
        db.consume_once(QUEUE)?;
    } else {
        db.set_with_ttl(QUEUE, &serde_json::to_string(pending)?, None)?;
    }
    Ok(())
}
