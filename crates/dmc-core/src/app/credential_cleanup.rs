//! Replay durable credential-deletion intents after the application lock has been acquired.

use super::normalized_key;
use crate::{security::VaultOp, AppConfig, DmcResult};

pub(super) const CLEANUP_PREFIX: &str = "core:account_credential_cleanup:";

/// Run under the exclusive application lock before making the core available.
pub(in crate::app) fn recover_credential_cleanups(
    db: &crate::storage::AppDb,
    config: &AppConfig,
    vault: &crate::security::CredentialVault,
) -> DmcResult<()> {
    for intent in db.keys_with_prefix(CLEANUP_PREFIX)? {
        let key = &intent[CLEANUP_PREFIX.len()..];
        if !config
            .accounts
            .iter()
            .any(|a| normalized_key(a.cred_key.as_deref()) == Some(key))
        {
            let ops = crate::app::VaultAuthCredentialStore::keys(key).map(VaultOp::remove);
            vault.update_batch(&ops)?;
        }
        db.consume_once(&intent)?;
    }
    Ok(())
}
