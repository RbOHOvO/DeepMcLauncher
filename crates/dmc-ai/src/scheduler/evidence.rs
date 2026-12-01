//! Bounded model summaries and pageable, session-bound structured diagnostic evidence.

use std::collections::BTreeMap;

use dmc_core::content::preflight::{PreflightReport, Severity};
use dmc_core::mc::clones::bisect::BisectView;
use dmc_core::security::RedactionExit;
use dmc_core::storage::ARTIFACT_EXTERNALIZE_THRESHOLD_BYTES;
use dmc_core::{AppCore, DmcResult};
use serde_json::{json, Value};

use super::evidence_io::{self, json_bytes, ArtifactFormat};
use super::execute::Executed;
use crate::diary::redact_value;

const INLINE_BYTES: usize = 2048;
// Leave room for the externalization receipt and any redaction markers.
const SUMMARY_BYTES: usize = INLINE_BYTES - 256;

pub(super) fn preflight(report: &PreflightReport, run_id: Option<&str>) -> DmcResult<Executed> {
    let mut counts = BTreeMap::<(Severity, &str), usize>::new();
    for finding in &report.findings {
        *counts.entry((finding.severity, &finding.code)).or_default() += 1;
    }
    let mut summary = json!({
        "status":"OK", "target":{"instance_id":report.target.instance_id,"clone_id":report.target.clone_id,
            "mutation_rev":report.target.mutation_rev},"run_id":run_id,
        "java":{"required_major":report.java.required_major,"selected_major":report.java.selected_major,
            "selected_arch":report.java.selected_arch,"rosetta":report.java.rosetta},
        "heap":{"xms_mib":report.heap.xms_mib,"xmx_mib":report.heap.xmx_mib,"host_mib":report.heap.host_mib},
        "finding_count":report.findings.len(),"finding_kind_count":counts.len(),"findings":[],
        "log_group_count":report.log_groups.len(),"log_groups":[],
        "repeat_count":report.log_groups.iter().map(|g| g.count).sum::<usize>(),
        "coverage":{"partial":report.coverage.partial,"omitted_group_count":report.coverage.omitted_group_count,
            "skipped_count":report.coverage.skipped_checks.len(),"skipped_checks":[]}
    });
    // IDs come from validated on-disk single segments. Keep room for findings in a
    // pack whose formal ID is close to the host filesystem's segment length limit.
    let mut used = json_bytes(&summary)?;
    for gap in &report.coverage.skipped_checks {
        push_bounded(
            &mut summary["coverage"]["skipped_checks"],
            json!(gap),
            &mut used,
            SUMMARY_BYTES - 720,
        )?;
    }
    for ((severity, code), count) in counts {
        push_bounded(
            &mut summary["findings"],
            json!({"code":code,"severity":severity,"count":count}),
            &mut used,
            SUMMARY_BYTES - 320,
        )?;
    }
    for group in &report.log_groups {
        push_bounded(
            &mut summary["log_groups"],
            json!({"kind":group.kind,"signature":group.signature,"count":group.count}),
            &mut used,
            SUMMARY_BYTES,
        )?;
    }
    Ok(Executed {
        value: summary,
        detail: Some(serde_json::to_value(report)?),
        ..Default::default()
    })
}

fn push_bounded(array: &mut Value, item: Value, used: &mut usize, limit: usize) -> DmcResult<()> {
    let delta = json_bytes(&item)? + 1;
    if *used + delta <= limit {
        array.as_array_mut().expect("summary array").push(item);
        *used += delta;
    }
    Ok(())
}

pub(super) fn bisect(view: &BisectView) -> DmcResult<Executed> {
    let receipt = view.receipt.as_ref().or(view.last_observation.as_ref()).map(|r| json!({
        "outcome":r.outcome,"source":r.source,"request":r.request,
        "observation":{"evidence_signature":r.observation.evidence_signature, "run_id":r.observation.run_id},
    }));
    let mut detail = serde_json::to_value(view)?;
    detail["remaining_count"] = json!(view.remaining_suspects.len());
    let trial = view.current_trial.as_ref().map(|t| {
        json!({
            "trial_id":t.trial_id,"run_id":t.run_id,"observed_outcome":t.observed_outcome,
            "observation":t.observation.as_ref().map(|o| json!({"evidence_signature":o.evidence_signature,"run_id":o.run_id})),
            "enabled_count":t.enabled_paths.len(),"disabled_count":t.disabled_paths.len(),
        })
    });
    let summary = json!({
        "status":"OK","clone_id":view.clone_id,"campaign_id":view.campaign_id,"phase":view.phase,
        "revision":view.revision,"changed":view.changed,"pending_recovery":view.pending_recovery,
        "current_trial":trial,"remaining_count":view.remaining_suspects.len(),
        "pinned_count":view.pinned_dependencies.len(),"estimated_remaining_trials":view.estimated_remaining_trials,
        "verdict":view.verdict,"receipt":receipt
    });
    Ok(Executed {
        value: summary,
        detail: Some(detail),
        ..Default::default()
    })
}

pub(super) async fn store(
    core: &AppCore,
    session_id: &str,
    command: &str,
    mut detail: Value,
    summary: &mut Value,
) -> DmcResult<Option<String>> {
    redact_value(core.redactor(), RedactionExit::ToolResult, &mut detail)?;
    if evidence_io::fits(&detail, ARTIFACT_EXTERNALIZE_THRESHOLD_BYTES) {
        if command == "mod.bisect" {
            *summary = detail;
        }
        return Ok(None);
    }
    let artifact = evidence_io::write(core, session_id, detail, ArtifactFormat::Records).await?;
    summary["artifact_id"] = json!(&artifact.artifact_id);
    summary["total_lines"] = json!(artifact.total_lines);
    Ok(Some(artifact.artifact_id))
}

/// Apply the final byte limit after redaction, which can expand a short secret into a
/// longer marker, and after adding artifact references. Keep original aggregate counts.
pub(super) fn bound_summary(summary: &mut Value) {
    if evidence_io::fits(summary, INLINE_BYTES) {
        return;
    }
    // A registered one-character secret can expand even a filesystem-valid target ID.
    for field in ["/target/instance_id", "/target/clone_id", "/run_id"] {
        if summary
            .pointer(field)
            .and_then(Value::as_str)
            .is_some_and(|s| s.len() > 240)
        {
            *summary.pointer_mut(field).expect("field present") = json!("<REDACTED:id>");
        }
    }
    let mut bytes = size(summary);
    let mut arrays = ["/log_groups", "/findings", "/coverage/skipped_checks"].map(|key| {
        let bytes = summary
            .pointer(key)
            .filter(|v| v.is_array())
            .map_or(0, size);
        (key, bytes)
    });
    while bytes > INLINE_BYTES {
        // Remove a tail item from the largest array. This retains the leading finding,
        // log family and coverage gap independently for as long as they fit.
        let largest = arrays
            .iter_mut()
            .filter(|(_, len)| *len > 2)
            .max_by_key(|(_, len)| *len);
        let Some((key, array_bytes)) = largest else {
            retain_summary_scalars(summary);
            break;
        };
        let array = summary
            .pointer_mut(key)
            .and_then(Value::as_array_mut)
            .expect("array present");
        let removed = size(&array.pop().expect("nonempty array")) + usize::from(!array.is_empty());
        *array_bytes -= removed;
        bytes -= removed;
    }
}

fn retain_summary_scalars(summary: &mut Value) {
    // Redaction can replace protocol field names too. Keep bounded safe scalars.
    let original = std::mem::take(summary);
    *summary = json!({"summary":"证据摘要超过显示上限"});
    for key in [
        "status",
        "artifact_id",
        "total_lines",
        "finding_count",
        "log_group_count",
        "repeat_count",
        "error",
    ] {
        if let Some(v) = original.get(key).filter(|v| size(v) <= 180) {
            summary[key] = v.clone();
        }
    }
}

fn size(value: &impl serde::Serialize) -> usize {
    json_bytes(value).expect("JSON values always serialize to the counting writer")
}

#[cfg(test)]
#[path = "evidence_budget_tests.rs"]
mod tests;
