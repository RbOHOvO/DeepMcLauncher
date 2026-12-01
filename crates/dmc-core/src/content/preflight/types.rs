//! Public inputs, typed findings and coverage for version one of the preflight report.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::content::crash::LogDiagnosticGroup;
use crate::java::HostPlatform;
use crate::types::{GameSpec, JavaRuntimeInfo, TargetArch};

/// Exactly one target and optional evidence run. Host overrides are Rust-only.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(from = "WireRequest")]
pub struct PreflightRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instance_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clone_id: Option<String>,
    pub run_id: Option<String>,
    #[serde(skip)]
    pub host_override: Option<PreflightHost>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(untagged, deny_unknown_fields)]
enum WireRequest {
    Instance {
        instance_id: String,
        run_id: Option<String>,
    },
    Clone {
        clone_id: String,
        run_id: Option<String>,
    },
}

impl JsonSchema for PreflightRequest {
    fn schema_name() -> String {
        "PreflightRequest".into()
    }

    fn json_schema(gen: &mut schemars::gen::SchemaGenerator) -> schemars::schema::Schema {
        WireRequest::json_schema(gen)
    }
}

impl From<WireRequest> for PreflightRequest {
    fn from(request: WireRequest) -> Self {
        match request {
            WireRequest::Instance {
                instance_id,
                run_id,
            } => Self {
                instance_id: Some(instance_id),
                run_id,
                ..Self::default()
            },
            WireRequest::Clone { clone_id, run_id } => Self {
                clone_id: Some(clone_id),
                run_id,
                ..Self::default()
            },
        }
    }
}

/// Trusted machine sample used in deterministic tests, never accepted from the command protocol.
#[derive(Debug, Clone)]
pub struct PreflightHost {
    pub platform: HostPlatform,
    pub physical_mib: Option<u64>,
    pub rosetta: Rosetta,
    pub probed_runtimes: Vec<JavaRuntimeInfo>,
    pub inherited_java_options: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Rosetta {
    NotApplicable,
    Installed,
    Missing,
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreflightTarget {
    pub instance_id: String,
    pub clone_id: Option<String>,
    pub mutation_rev: u64,
    pub config_fingerprint: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreflightJava {
    pub required_major: Option<u32>,
    pub selected_major: Option<u32>,
    pub selected_arch: Option<TargetArch>,
    pub source: String,
    pub rosetta: Rosetta,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreflightHeap {
    pub xms_mib: Option<u64>,
    pub xmx_mib: Option<u64>,
    pub host_mib: Option<u64>,
    pub active_collectors: Vec<String>,
    pub coverage: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Error,
    Warning,
    Advisory,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Confidence {
    Confirmed,
    Possible,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceKind {
    InstanceConfig,
    Jar,
    RunLog,
    VersionManifest,
    LoaderPatch,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreflightEvidence {
    pub source_kind: EvidenceKind,
    pub relative_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub declared_version: Option<String>,
    pub first_line: Option<usize>,
    pub last_line: Option<usize>,
}

impl PreflightEvidence {
    pub(super) fn file(source_kind: EvidenceKind, path: impl Into<String>) -> Self {
        Self {
            source_kind,
            relative_path: path.into(),
            declared_version: None,
            first_line: None,
            last_line: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreflightFinding {
    pub code: String,
    pub severity: Severity,
    pub confidence: Confidence,
    pub subjects: Vec<String>,
    pub evidence: Vec<PreflightEvidence>,
    pub action_hint_zh: String,
}

impl PreflightFinding {
    pub(super) fn new(
        code: &str,
        severity: Severity,
        subjects: Vec<String>,
        evidence: Vec<PreflightEvidence>,
        hint: &str,
    ) -> Self {
        Self {
            code: code.into(),
            severity,
            confidence: Confidence::Confirmed,
            subjects,
            evidence,
            action_hint_zh: hint.into(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PreflightCoverage {
    pub partial: bool,
    pub skipped_checks: Vec<String>,
    pub omitted_group_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreflightReport {
    pub schema_version: u32,
    pub target: PreflightTarget,
    pub game: GameSpec,
    pub java: PreflightJava,
    pub heap: PreflightHeap,
    pub findings: Vec<PreflightFinding>,
    pub log_groups: Vec<LogDiagnosticGroup>,
    pub coverage: PreflightCoverage,
}
