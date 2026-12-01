//! Cache the two encoded system messages for the most recent snapshot and redaction revision.

use std::fmt;
use std::sync::{Arc, Mutex, Weak};

use dmc_core::security::Redactor;
use dmc_core::DmcResult;
use serde_json::Value;

use super::redaction::checked_frozen_messages;
use crate::prompt::Prompt;

#[derive(Clone, Default, Debug)]
pub(in crate::llm) struct PrefixCache(Arc<Mutex<Option<Entry>>>);

#[derive(Debug)]
struct Entry {
    snapshot: Weak<Value>,
    revision: u64,
    messages: Arc<EncodedPrefix>,
}

impl PrefixCache {
    /// The owning client fixes dictionary identity. Its transport rechecks the revision before send.
    pub(super) fn get(
        &self,
        prompt: &Prompt,
        redactor: &Redactor,
        revision: u64,
    ) -> DmcResult<Arc<EncodedPrefix>> {
        let snapshot = Arc::downgrade(prompt.snapshot_handle());
        {
            let cached = self.0.lock().unwrap_or_else(|error| error.into_inner());
            if let Some(entry) = cached.as_ref() {
                if entry.revision == revision && entry.snapshot.ptr_eq(&snapshot) {
                    return Ok(entry.messages.clone());
                }
            }
        }
        let messages = Arc::new(encode_frozen_messages(prompt, redactor)?);
        *self.0.lock().unwrap_or_else(|error| error.into_inner()) = Some(Entry {
            snapshot,
            revision,
            messages: messages.clone(),
        });
        Ok(messages)
    }
}

/// Only constructed after validating the JSON tree and the assembled wire messages.
pub(super) struct EncodedPrefix(Vec<u8>);

impl EncodedPrefix {
    pub(super) fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

impl fmt::Debug for EncodedPrefix {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EncodedPrefix")
            .field("len", &self.0.len())
            .finish()
    }
}

/// Encode both full objects, without the surrounding array delimiters.
pub(super) fn encode_frozen_messages(
    prompt: &Prompt,
    redactor: &Redactor,
) -> DmcResult<EncodedPrefix> {
    let [system, snapshot] = checked_frozen_messages(prompt, redactor)?;
    let mut bytes = serde_json::to_vec(&system)?;
    bytes.push(b',');
    serde_json::to_writer(&mut bytes, &snapshot)?;
    Ok(EncodedPrefix(bytes))
}
