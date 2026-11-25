//! 安全沙盒、加密凭据保险箱、5 出口全局脱敏与 L1–L3 命令风险定级（`security` 模块总入口）。
//!
//! 严守 INV-03（不可伪造 L3 桌面弹窗审批与实例沙盒边界）与 INV-04（私有加密凭据及 `<REDACTED:...>` 全局脱敏）。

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
