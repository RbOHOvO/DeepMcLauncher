//! Credential storage, shared output redaction, path validation and command risk classification.
pub mod redactor;
pub mod risk;
pub mod sandbox;
pub mod vault;

pub use redactor::{redact_line, RedactionExit, Redactor};
pub use risk::{evaluate_risk, RiskTarget};
pub use sandbox::resolve_in_sandbox;
pub use vault::CredentialVault;
