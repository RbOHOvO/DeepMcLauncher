//! 统一结构化错误码与跨层错误转换（Unified error codes, CLI exit mapping & I/O/SQLite conversions）。
//!
//! 供 `dmc-core`、`dmc-ai`、`dmc-cli` 与桌面端共用，确保磁盘写满（`DISK_FULL`）、沙盒越界、
//! L3 审批门禁等错误在所有出口保持一致的机器可读语义。

use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// 跨 Crate 统一结果别名，供 `dmc-core`、`dmc-ai`、`dmc-cli` 与桌面端共用。
pub type DmcResult<T> = Result<T, DmcError>;

/// 三端统一机器可读错误码（序列化为 `SCREAMING_SNAKE_CASE`），
/// 供 Tauri `invoke`、本机 HTTP API、`dmc` CLI 与 AI 工具共用。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ErrorCode {
    /// 调用参数缺失、格式非法或未通过边界校验。
    InvalidParams,
    /// 请求的资源（实例、文件、版本或记录）不存在。
    NotFound,
    /// 指定的运行进程 `run_id` 不存在或已退出。
    ProcessNotFound,
    /// 网络连接、DNS/DoH 或上游 HTTP 通信失败（通常可重试）。
    NetworkError,
    /// 下载文件 SHA-1 / SHA-256 哈希校验不匹配。
    HashMismatch,
    /// 目标磁盘或 SQLite 所在分区剩余空间不足。
    DiskFull,
    /// 账号登录、令牌刷新或外置认证失败。
    AuthFailed,
    /// 凭据密钥文件权限过宽（非 Unix `0600` 或 Windows 非唯一当前用户 DACL）。
    CredentialsInsecurePermissions,
    /// 目标实例正在运行中、存在未核实 `STARTING` 进程或正处于未完成变更恢复期。
    InstanceBusy,
    /// 应用副本或启动准备期间，正式实例配置已被其他写者并发修改。
    CloneBaseConflict,
    /// An active bisection owns this clone’s mod mask.
    BisectActive,
    /// 已审批的具体内容与当前状态不一致。
    Conflict,
    /// 快照回滚预检发现所需本地绝版文件已缺失，已中止以防半残。
    RollbackMissingFiles,
    /// Mod 依赖版本冲突或加载顺序存在环。
    DepConflict,
    /// 全部下载镜像源均已关闭，下载任务优雅暂停。
    PausedNoMirror,
    /// 路径越出实例沙盒或试图经普通工作区接口修改受保护元数据。
    SandboxViolation,
    /// 命中 L2 中危操作，需二次确认或附带有效 `confirm_token`。
    ConfirmationRequired,
    /// 命中 L3 极危操作，但桌面端未打开，无法弹出人类确认红框。
    GuiNotConnected,
    /// 玩家在 L2/L3 审批弹窗中点击了拒绝。
    ApprovalDenied,
    /// L3 红框审批超过 60 秒固定有效期，已自动撤回。
    ApprovalTimeout,
    /// 任务或生成过程被用户主动取消。
    Cancelled,
    /// 上次执行因程序异常退出中断，状态未知且绝不静默重跑。
    Interrupted,
    /// 未分类的内部 I/O、数据库或运行时错误。
    InternalError,
}

impl ErrorCode {
    /// 返回错误码对应的标准 `SCREAMING_SNAKE_CASE` 字符串表示。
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
            Self::BisectActive => "BISECT_ACTIVE",
            Self::Conflict => "CONFLICT",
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

    /// 将错误码映射为标准 `dmc` CLI 退出码（`1` 通用失败、`2` 参数错误、`3` 需 L2 确认、`4` L3 拦截/未连接）。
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

/// 后端所有操作统一返回的可行动结构化错误（带错误码、是否可重试与纠偏提示）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, thiserror::Error)]
#[error("[{code}] {message}")]
pub struct DmcError {
    /// 机器可读错误码。
    pub code: ErrorCode,
    /// 面向玩家与排错日志的清晰错误描述（不得包含明文凭据）。
    pub message: String,
    /// 标识调用方或 AI 工具是否可安全重试该操作。
    pub retryable: bool,
    /// 可选的下一步纠偏建议（供界面引导与 AI 自纠错）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    /// Whether a failed mutation actually restored its previous configuration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rolled_back: Option<bool>,
}

impl DmcError {
    /// 构造默认不可重试的结构化错误。
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            retryable: false,
            hint: None,
            rolled_back: None,
        }
    }

    /// 构造可重试的结构化错误（如网络抖动、实例正忙、无活跃镜像）。
    pub fn retryable(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            retryable: true,
            hint: None,
            rolled_back: None,
        }
    }

    /// 附加下一步纠偏提示文案。
    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    /// 返回对应的 `dmc` CLI 退出码（`1..=4`）。
    pub const fn exit_code(&self) -> i32 {
        self.code.exit_code()
    }

    /// 构造 `INVALID_PARAMS` 参数非法错误。
    pub fn invalid_params(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::InvalidParams, message)
    }

    /// 构造 `NOT_FOUND` 资源不存在错误。
    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::NotFound, message)
    }

    /// 构造 `PROCESS_NOT_FOUND` 运行进程不存在错误。
    pub fn process_not_found(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::ProcessNotFound, message)
    }

    /// 构造可重试的 `NETWORK_ERROR` 网络错误。
    pub fn network(message: impl Into<String>) -> Self {
        Self::retryable(ErrorCode::NetworkError, message)
    }

    /// 构造可重试的 `HASH_MISMATCH` 哈希校验失败错误。
    pub fn hash_mismatch(message: impl Into<String>) -> Self {
        Self::retryable(ErrorCode::HashMismatch, message)
    }

    /// 构造 `DISK_FULL` 磁盘空间不足错误。
    pub fn disk_full(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::DiskFull, message)
    }

    /// 构造 `AUTH_FAILED` 登录认证失败错误。
    pub fn auth_failed(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::AuthFailed, message)
    }

    /// 构造 `CREDENTIALS_INSECURE_PERMISSIONS` 凭据权限不安全错误。
    pub fn credentials_insecure(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::CredentialsInsecurePermissions, message)
    }

    /// 构造可重试的 `INSTANCE_BUSY` 实例占用或未完成恢复错误。
    pub fn instance_busy(message: impl Into<String>) -> Self {
        Self::retryable(ErrorCode::InstanceBusy, message)
    }

    /// 构造已审批内容变更的 `CONFLICT` 错误。
    pub fn conflict(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Conflict, message)
    }

    /// 构造 `SANDBOX_VIOLATION` 沙盒越界硬拒错误。
    pub fn sandbox_violation(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::SandboxViolation, message)
    }

    /// 构造可重试的 `PAUSED_NO_MIRROR` 全源关闭暂停错误。
    pub fn paused_no_mirror(message: impl Into<String>) -> Self {
        Self::retryable(ErrorCode::PausedNoMirror, message)
    }

    /// 构造 `CONFIRMATION_REQUIRED`（L2 需二次确认，CLI 退出码 `3`）。
    pub fn confirmation_required(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::ConfirmationRequired, message)
    }

    /// 构造 `GUI_NOT_CONNECTED`（L3 桌面未连接，CLI 退出码 `4`）。
    pub fn gui_not_connected(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::GuiNotConnected, message)
    }

    /// 构造 `APPROVAL_DENIED`（玩家拒绝审批，CLI 退出码 `4`）。
    pub fn approval_denied(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::ApprovalDenied, message)
    }

    /// 构造 `APPROVAL_TIMEOUT`（L3 审批 60 秒超时，CLI 退出码 `4`）。
    pub fn approval_timeout(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::ApprovalTimeout, message)
    }

    /// 构造 `ROLLBACK_MISSING_FILES` 回滚预检缺件错误。
    pub fn rollback_missing_files(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::RollbackMissingFiles, message)
    }

    /// 构造 `CANCELLED` 任务主动取消错误。
    pub fn cancelled(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Cancelled, message)
    }

    /// 构造 `INTERNAL_ERROR` 内部错误。
    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::InternalError, message)
    }
}

impl From<std::io::Error> for DmcError {
    fn from(err: std::io::Error) -> Self {
        // 精准保留 `NotFound` 与 `StorageFull` 语义，避免写盘满载被掩盖成泛化内部错误。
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
        // 识别底层 `SQLITE_FULL` 并映射为 `DISK_FULL`，便于上层与 UI 准确提示清理空间。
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
