//! Scan one physical JAR tree and retain the stage and category of a failed scan.

use super::{
    empty_jar, parsers::parse_with_aliases, BudgetedZipIndex, InspectedJar, JarClassification,
    JarParseOutcome, JarScanBudget, JarScanBudgetConfig, JarSource,
};
use crate::error::{DmcError, ErrorCode};
use crate::traits::ReadOnlyZipIndex;
use crate::types::LoaderKind;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{BufReader, Cursor};

/// Classifies what a bounded metadata scan could establish.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum JarIntegrityIssue {
    /// The JAR contains no bytes.
    ZeroByte,
    /// A ZIP directory, local header or selected entry is invalid.
    InvalidZip,
    /// The loader descriptor is malformed or references a missing member.
    MalformedDescriptor,
    /// The root exhausted its depth, member count or byte budget.
    BudgetExceeded,
    /// File access failed; integrity is unknown.
    Unreadable,
}

pub(super) struct ScanFailure {
    pub(super) error: DmcError,
    pub(super) kind: JarIntegrityIssue,
}

impl ScanFailure {
    fn new(error: DmcError, fallback: JarIntegrityIssue) -> Self {
        let kind = if error.message.starts_with("JAR_BUDGET_EXCEEDED：") {
            JarIntegrityIssue::BudgetExceeded
        } else if error.message.starts_with("JAR_ZERO_BYTE：") {
            JarIntegrityIssue::ZeroByte
        } else if error.message.starts_with("JAR_INVALID_ZIP：") {
            JarIntegrityIssue::InvalidZip
        } else if error.code == ErrorCode::InternalError {
            JarIntegrityIssue::Unreadable
        } else {
            fallback
        };
        Self { error, kind }
    }

    fn archive(error: DmcError) -> Self {
        Self::new(error, JarIntegrityIssue::InvalidZip)
    }
    fn descriptor(error: DmcError) -> Self {
        Self::new(error, JarIntegrityIssue::MalformedDescriptor)
    }
}

pub(super) fn unreadable_jar(name: &str, error: DmcError) -> InspectedJar {
    InspectedJar {
        classification: JarClassification::CorruptedJar,
        integrity_issue: Some(JarIntegrityIssue::Unreadable),
        error: Some(error.message),
        ..empty_jar(JarSource {
            file_name: name.to_owned(),
            nested_entries: Vec::new(),
        })
    }
}

pub(super) fn scan_root(
    file: &File,
    loader: LoaderKind,
    config: JarScanBudgetConfig,
    source: JarSource,
) -> Result<InspectedJar, ScanFailure> {
    let budget = JarScanBudget::new(config);
    let zip = BudgetedZipIndex::new(BufReader::new(file), budget.clone())
        .map_err(ScanFailure::archive)?;
    scan_jar(&zip, loader, &budget, source)
}

fn scan_jar<R: std::io::Read + std::io::Seek + Send>(
    zip: &BudgetedZipIndex<R>,
    loader: LoaderKind,
    budget: &JarScanBudget,
    source: JarSource,
) -> Result<InspectedJar, ScanFailure> {
    let (outcome, metadata) = parse_with_aliases(zip, loader).map_err(ScanFailure::descriptor)?;
    let optifine_marker = [
        "optifine/OptiFineClassTransformer.class",
        "optifine/Installer.class",
        "net/optifine/Config.class",
    ]
    .iter()
    .any(|entry| zip.contains_entry(entry));
    let (classification, meta) = match outcome {
        JarParseOutcome::Unknown => {
            return Ok(InspectedJar {
                optifine_marker,
                top_level_packages: zip.collect_top_level_packages(),
                ..empty_jar(source)
            })
        }
        JarParseOutcome::CorruptedJar(error) => return Err(ScanFailure::descriptor(error)),
        JarParseOutcome::Parsed(meta) => (JarClassification::Parsed, meta),
        JarParseOutcome::WrongLoader { meta, .. } => (JarClassification::WrongLoader, meta),
    };
    let mut jar = InspectedJar {
        classification,
        loader: Some(meta.loader),
        mods: meta.mods,
        provided_versions: metadata.alias_versions,
        alternative_ranges: metadata.alternative_ranges,
        optifine_marker,
        top_level_packages: meta.top_level_packages,
        ..empty_jar(source)
    };
    let mut entries = meta.nested_jar_paths;
    if entries.is_empty() {
        return Ok(jar); // The current layer's package index is already sorted and unique.
    }
    entries.sort_unstable();
    entries.dedup();
    for entry in entries {
        let mut child = jar.source.clone();
        child.nested_entries.push(entry.replace('\\', "/"));
        let result = (|| {
            budget
                .check_depth(child.nested_entries.len())
                .map_err(ScanFailure::archive)?;
            let bytes = zip
                .read_nested_jar_bytes(&entry)
                .map_err(ScanFailure::descriptor)?;
            let nested = BudgetedZipIndex::new(Cursor::new(bytes), budget.clone())
                .map_err(ScanFailure::archive)?;
            scan_jar(&nested, loader, budget, child)
        })();
        let nested = result.map_err(|mut err| {
            err.error.message = format!("{entry} 中的 {}", err.error.message);
            err
        })?;
        jar.top_level_packages
            .extend(nested.top_level_packages.iter().cloned());
        jar.nested_mods.push(nested);
    }
    jar.top_level_packages.sort_unstable();
    jar.top_level_packages.dedup();
    Ok(jar)
}
