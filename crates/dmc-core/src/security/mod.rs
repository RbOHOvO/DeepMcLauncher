//! Credential storage, shared output redaction, path validation and command risk classification.
//! 安全与脱敏防线：`credentials.enc` 凭据保险箱、5 出口全局脱敏器、沙盒路径解析与 L1–L3 风险定级。

pub mod redactor;
pub mod risk;
pub mod sandbox;
pub mod vault;

pub use redactor::{
    redact_line, redact_single_url, redact_urls_in_text, RedactionExit, Redactor,
    MAX_STREAM_LINE_BYTES,
};
pub use risk::{evaluate_risk, RiskTarget};
pub use sandbox::resolve_in_sandbox;
pub use vault::{CredentialVault, VaultOp};
