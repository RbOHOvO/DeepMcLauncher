//! Deterministic offline diagnosis from a target's local files and cached launch metadata.

mod heap;
mod jar;
mod jvm;
mod render;
mod types;

pub use types::*;

use std::path::Path;
use tokio_util::sync::CancellationToken;

use crate::content::checked_path;
use crate::content::crash::diagnostic_groups;
use crate::content::inspector::{inspect_instance, InspectInstanceRequest, InspectionReport};
use crate::mc::VersionJson;
use crate::security::{RedactionExit, Redactor};
use crate::{ActiveRunRecord, DmcError, DmcResult, InstanceConfig, LoaderProfilePatch};

pub(crate) struct PreflightInput<'a> {
    pub root: &'a Path,
    pub target: PreflightTarget,
    pub config: &'a InstanceConfig,
    pub version: Option<&'a VersionJson>,
    pub patch: Option<&'a LoaderProfilePatch>,
    pub host: &'a PreflightHost,
    pub global_memory: u32,
    pub run: Option<&'a ActiveRunRecord>,
    pub redactor: &'a Redactor,
}

pub(crate) fn inspect(
    input: PreflightInput<'_>,
    cancel: &CancellationToken,
) -> DmcResult<PreflightReport> {
    let config = input.config;
    let mut coverage = PreflightCoverage::default();
    let mut findings = Vec::new();
    let java = jvm::runtime(
        config,
        input.version,
        input.host,
        &mut coverage.skipped_checks,
        &mut findings,
    )?;
    let heap = heap::heap(
        config,
        input.version,
        input.patch,
        input.global_memory,
        input.host,
        &mut findings,
    );
    coverage.skipped_checks.extend_from_slice(&heap.coverage);
    check_cancel(cancel)?;
    let inspection = inspect_mods(&input, &java)?;
    check_cancel(cancel)?;
    let diagnostics = diagnostic_groups(input.root, input.run, input.redactor)?;
    coverage.omitted_group_count = diagnostics.omitted_group_count;
    if diagnostics.partial {
        coverage.skipped_checks.push("log_window".into());
    }
    let layers = jar::layers(&inspection);
    jar::check(
        &inspection,
        &layers,
        &mut findings,
        &mut coverage.skipped_checks,
    );
    render::check(
        config.game.loader,
        &inspection,
        &layers,
        &diagnostics.groups,
        &mut findings,
    );
    let mut report = PreflightReport {
        schema_version: 1,
        target: input.target,
        game: config.game.clone(),
        java,
        heap,
        findings,
        log_groups: diagnostics.groups,
        coverage,
    };
    finalize(&mut report, input.redactor);
    check_cancel(cancel)?;
    Ok(report)
}

fn inspect_mods(input: &PreflightInput<'_>, java: &PreflightJava) -> DmcResult<InspectionReport> {
    inspect_instance(&InspectInstanceRequest {
        mods_dir: checked_path(input.root, "mods")?,
        mc_version: input.config.game.mc_version.clone(),
        java_major: java.selected_major.or(java.required_major).unwrap_or(0),
        loader: input.config.game.loader,
        loader_version: input.config.game.loader_version.clone(),
        budget: Default::default(),
    })
}

fn finalize(report: &mut PreflightReport, redactor: &Redactor) {
    let redact = |s: &mut String| {
        *s = redactor.redact_for_exit(RedactionExit::ToolResult, s);
    };
    for f in &mut report.findings {
        f.subjects.iter_mut().for_each(redact);
        for e in &mut f.evidence {
            redact(&mut e.relative_path);
            if let Some(version) = &mut e.declared_version {
                redact(version);
            }
        }
    }
    report.findings.sort_by(|a, b| {
        (a.severity, a.confidence, &a.code, &a.subjects).cmp(&(
            b.severity,
            b.confidence,
            &b.code,
            &b.subjects,
        ))
    });
    let coverage = &mut report.coverage;
    coverage.skipped_checks.sort();
    coverage.skipped_checks.dedup();
    coverage.partial = !coverage.skipped_checks.is_empty() || coverage.omitted_group_count != 0;
    redact(&mut report.game.mc_version);
    redact(&mut report.game.loader_version);
    redact(&mut report.target.instance_id);
    if let Some(id) = &mut report.target.clone_id {
        redact(id);
    }
}

pub(crate) fn check_cancel(cancel: &CancellationToken) -> DmcResult<()> {
    if cancel.is_cancelled() {
        Err(DmcError::cancelled("Preflight cancelled"))
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests;
