//! 统一结构化错误码与跨层错误转换（Unified error codes, CLI exit mapping & I/O/SQLite conversions）。
//!
//! 供 `dmc-core`、`dmc-ai`、`dmc-cli` 与桌面端共用，确保磁盘写满（`DISK_FULL`）、沙盒越界、
//! L3 审批门禁等错误在所有出口保持一致的机器可读语义。

use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Unified result alias used across `dmc-core`, `dmc-ai`, `dmc-cli`, and desktop bindings.
pub type DmcResult<T> = Result<T, DmcError>;

/// Standard machine-readable error codes shared by Tauri invoke, local HTTP API, CLI, and AI tools.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ErrorCode {
    InvalidParams,
    NotFound,
    ProcessNotFound,
    NetworkError,
    HashMismatch,
    DiskFull,
    AuthFailed,
    CredentialsInsecurePermissions,
    InstanceBusy,
    CloneBaseConflict,
    RollbackMissingFiles,
    DepConflict,
    PausedNoMirror,
    SandboxViolation,
    ConfirmationRequired,
    GuiNotConnected,
    ApprovalDenied,
    ApprovalTimeout,
    Cancelled,
    Interrupted,
    InternalError,
}

impl ErrorCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidParams => "INVALID_PARAMS",
            Self::NotFound => "NOT_FOUND",
            Self::ProcessNotFound => "PROCESS_NOT_FOUND",
            Self::NetworkError => "NETWORK_ERROR",
            Self::HashMismatch => "HASH_MISMATCH",
            Self::DiskFull => "DISK_FULL",
            Self::AuthFailed => "AUTH_FAILED",
            Self::CredentialsInsecurePermissions => "CREDENTIALS_INSECURE_PERMISSIONS",
            Self::InstanceBusy => "INSTANCE_BUSY",
            Self::CloneBaseConflict => "CLONE_BASE_CONFLICT",
            Self::RollbackMissingFiles => "ROLLBACK_MISSING_FILES",
            Self::DepConflict => "DEP_CONFLICT",
            Self::PausedNoMirror => "PAUSED_NO_MIRROR",
            Self::SandboxViolation => "SANDBOX_VIOLATION",
            Self::ConfirmationRequired => "CONFIRMATION_REQUIRED",
            Self::GuiNotConnected => "GUI_NOT_CONNECTED",
            Self::ApprovalDenied => "APPROVAL_DENIED",
            Self::ApprovalTimeout => "APPROVAL_TIMEOUT",
            Self::Cancelled => "CANCELLED",
            Self::Interrupted => "INTERRUPTED",
            Self::InternalError => "INTERNAL_ERROR",
        }
    }

    /// Maps an error code onto the standardized `dmc` CLI exit codes (`1..=4`).
    pub const fn exit_code(self) -> i32 {
        match self {
            Self::InvalidParams => 2,
            Self::ConfirmationRequired => 3,
            Self::GuiNotConnected | Self::ApprovalDenied | Self::ApprovalTimeout => 4,
            _ => 1,
        }
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Actionable structured error returned by all DeepMinecraft backend operations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, thiserror::Error)]
#[error("[{code}] {message}")]
pub struct DmcError {
    pub code: ErrorCode,
    pub message: String,
    pub retryable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

impl DmcError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            retryable: false,
            hint: None,
        }
    }

    pub fn retryable(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            retryable: true,
            hint: None,
        }
    }

    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    pub const fn exit_code(&self) -> i32 {
        self.code.exit_code()
    }

    pub fn invalid_params(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::InvalidParams, message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::NotFound, message)
    }

    pub fn process_not_found(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::ProcessNotFound, message)
    }

    pub fn network(message: impl Into<String>) -> Self {
        Self::retryable(ErrorCode::NetworkError, message)
    }

    pub fn hash_mismatch(message: impl Into<String>) -> Self {
        Self::retryable(ErrorCode::HashMismatch, message)
    }

    pub fn disk_full(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::DiskFull, message)
    }

    pub fn auth_failed(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::AuthFailed, message)
    }

    pub fn credentials_insecure(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::CredentialsInsecurePermissions, message)
    }

    pub fn instance_busy(message: impl Into<String>) -> Self {
        Self::retryable(ErrorCode::InstanceBusy, message)
    }

    pub fn sandbox_violation(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::SandboxViolation, message)
    }

    pub fn paused_no_mirror(message: impl Into<String>) -> Self {
        Self::retryable(ErrorCode::PausedNoMirror, message)
    }

    pub fn confirmation_required(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::ConfirmationRequired, message)
    }

    pub fn gui_not_connected(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::GuiNotConnected, message)
    }

    pub fn approval_denied(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::ApprovalDenied, message)
    }

    pub fn approval_timeout(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::ApprovalTimeout, message)
    }

    pub fn rollback_missing_files(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::RollbackMissingFiles, message)
    }

    pub fn cancelled(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Cancelled, message)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::InternalError, message)
    }
}

impl From<std::io::Error> for DmcError {
    fn from(err: std::io::Error) -> Self {
        match err.kind() {
            std::io::ErrorKind::NotFound => Self::not_found(err.to_string()),
            std::io::ErrorKind::StorageFull => Self::disk_full(format!("Disk full: {err}")),
            _ => Self::internal(format!("I/O error: {err}")),
        }
    }
}

impl From<serde_json::Error> for DmcError {
    fn from(err: serde_json::Error) -> Self {
        Self::invalid_params(format!("JSON error: {err}"))
    }
}

impl From<toml::de::Error> for DmcError {
    fn from(err: toml::de::Error) -> Self {
        Self::invalid_params(format!("TOML parse error: {err}"))
    }
}

impl From<toml::ser::Error> for DmcError {
    fn from(err: toml::ser::Error) -> Self {
        Self::internal(format!("TOML serialize error: {err}"))
    }
}

impl From<rusqlite::Error> for DmcError {
    fn from(err: rusqlite::Error) -> Self {
        if matches!(
            &err,
            rusqlite::Error::SqliteFailure(ffi_err, _)
                if ffi_err.code == rusqlite::ErrorCode::DiskFull
        ) {
            Self::disk_full(format!("SQLite disk full: {err}"))
        } else {
            Self::internal(format!("SQLite error: {err}"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn io_storage_full_and_sqlite_disk_full_map_to_disk_full_code() {
        let io_full = std::io::Error::new(std::io::ErrorKind::StorageFull, "no space left");
        let mapped_io = DmcError::from(io_full);
        assert_eq!(mapped_io.code, ErrorCode::DiskFull);

        let sqlite_full = rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_FULL),
            Some("database or disk is full".to_string()),
        );
        let mapped_sql = DmcError::from(sqlite_full);
        assert_eq!(mapped_sql.code, ErrorCode::DiskFull);

        let sqlite_other = rusqlite::Error::InvalidQuery;
        assert_eq!(DmcError::from(sqlite_other).code, ErrorCode::InternalError);
    }
}
