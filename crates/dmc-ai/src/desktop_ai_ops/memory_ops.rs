//! Desktop memory previews, optimistic edits and formal-instance transaction receipts.

use std::sync::Arc;

use dmc_core::app::InstanceNotesRead;
use dmc_core::storage::validate_id;
use dmc_core::{DmcError, DmcResult, ErrorCode};
use serde_json::{json, Value};

use crate::desktop_bridge::DesktopBridge;
use crate::desktop_schema::{AiMemoryGetParams, AiMemorySetParams};
use crate::memory_store::{
    merge_memory_content, read_global_memory, read_instance_notes, require_editable,
    update_global_memory, write_instance_notes, GLOBAL_MEMORY_MAX_BYTES, INSTANCE_NOTES_MAX_BYTES,
};

pub(super) async fn memory_get(bridge: &DesktopBridge, p: AiMemoryGetParams) -> DmcResult<Value> {
    let instance_id = p
        .instance_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let instance = match instance_id {
        Some(id) => Some(read_instance_notes(&bridge.core, id).await?),
        None => None,
    };
    let core = Arc::clone(&bridge.core);
    let global = crate::blocking::run(move || read_global_memory(&core)).await?;
    let instance = instance.as_ref();
    Ok(json!({
        "global_memory": global.content,
        "global_bytes": global.content.len(),
        "global_max_bytes": GLOBAL_MEMORY_MAX_BYTES,
        "global_total_bytes": global.total_bytes,
        "global_truncated": global.truncated,
        "global_sha256": global.sha256,
        "global_contains_redactions": global.contains_redactions,
        "instance_id": instance_id,
        "instance_notes": instance.map(|n| &n.content),
        "instance_bytes": instance.map_or(0, |n| n.content.len()),
        "instance_max_bytes": INSTANCE_NOTES_MAX_BYTES,
        "instance_total_bytes": instance.map_or(0, |n| n.total_bytes),
        "instance_truncated": instance.is_some_and(|n| n.truncated),
        "instance_sha256": instance.and_then(|n| n.sha256.as_deref()),
        "instance_contains_redactions": instance.is_some_and(|n| n.contains_redactions),
    }))
}

pub(super) async fn memory_set(bridge: &DesktopBridge, p: AiMemorySetParams) -> DmcResult<Value> {
    let scope = p.scope.trim().to_ascii_lowercase();
    let instance_id = p
        .instance_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(id) = instance_id {
        validate_id(id)?;
    }
    if p.expected_sha256.is_some() && p.expected_absent {
        return Err(DmcError::invalid_params(
            "expected_sha256 与 expected_absent 不能同时指定。",
        ));
    }
    match scope.as_str() {
        "global" => {
            let core = Arc::clone(&bridge.core);
            let saved = crate::blocking::run(move || {
                update_global_memory(&core, |note| {
                    check_precondition(note, p.expected_sha256.as_deref(), p.expected_absent)?;
                    merge_memory_content(
                        "",
                        "replace",
                        &p.content,
                        GLOBAL_MEMORY_MAX_BYTES,
                        core.redactor(),
                    )
                })
            })
            .await?;
            Ok(
                json!({"saved": true, "scope": scope, "instance_id": instance_id, "bytes": saved.bytes, "sha256": saved.sha256}),
            )
        }
        "instance" => {
            let id = instance_id
                .ok_or_else(|| DmcError::invalid_params("保存版本笔记必须提供 instance_id。"))?;
            // Older clients can edit a complete, unmasked document. Bind their write to exactly
            // what we just observed; explicit preconditions go straight to the locked core CAS.
            let expected = if p.expected_sha256.is_none() && !p.expected_absent {
                let note = read_instance_notes(&bridge.core, id).await?;
                require_editable(&note)?;
                note.sha256
            } else {
                p.expected_sha256
            };
            let content = merge_memory_content(
                "",
                "replace",
                &p.content,
                INSTANCE_NOTES_MAX_BYTES,
                bridge.core.redactor(),
            )?;
            let (receipt, saved) = write_instance_notes(
                &bridge.core,
                id,
                &content,
                expected.as_deref(),
                "ai.memory_set",
            )
            .await?;
            Ok(json!({
                "saved": true, "scope": scope, "instance_id": id, "bytes": saved.bytes, "sha256": saved.sha256,
                "before_rev": receipt.before_rev, "after_rev": receipt.after_rev, "snapshot_id": receipt.snapshot_id,
            }))
        }
        _ => Err(DmcError::invalid_params(
            "scope 必须为 global 或 instance。",
        )),
    }
}

fn check_precondition(note: &InstanceNotesRead, sha: Option<&str>, absent: bool) -> DmcResult<()> {
    if sha.is_none() && !absent {
        return require_editable(note);
    }
    if sha != note.sha256.as_deref() {
        return Err(DmcError::new(
            ErrorCode::CloneBaseConflict,
            "全局记忆自上次读取以来已更改。",
        ));
    }
    Ok(())
}
