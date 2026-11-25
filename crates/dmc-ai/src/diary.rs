//! 会话 JSONL 事件、作用域路径与逐条脱敏追加。

use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

use dmc_core::security::{resolve_in_sandbox, RedactionExit, Redactor};
use dmc_core::storage::{validate_id, FsPaths};
use dmc_core::{DmcError, DmcResult, SandboxAccessMode};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{compaction::WorkingMemoryCard, llm::UsageStats, undo::TurnSnapshotRefRecord};

/// 会话所属的存储作用域。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SessionScope {
    /// 全局会话。
    Global,
    /// 指定正式实例的会话。
    Instance {
        /// 实例 ID。
        instance_id: String,
    },
}

/// 历史分叉的来源节点，序号从零起算。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForkOrigin {
    /// 原会话 ID。
    pub session_id: String,
    /// 原会话中包含在分叉内的最后一个事件序号。
    pub from_seq: u64,
}

/// 工具调用的真实结账状态。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ToolResultStatus {
    /// 已完成。
    Ok,
    /// 已执行且失败。
    Error,
    /// 异常中断，执行状态未知。
    Interrupted,
    /// 玩家拒绝审批。
    ApprovalDenied,
    /// 审批超时。
    ApprovalTimeout,
    /// 取消时尚未执行或安全中止。
    Cancelled,
}

/// 玩家确认卡的结账状态。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeedbackDecision {
    /// 玩家批准。
    Approved,
    /// 玩家拒绝。
    Denied,
    /// 等待超时。
    Timeout,
    /// 用户取消。
    Cancelled,
    /// 软件重启后合成关闭。
    Interrupted,
}

/// 一条只追加的会话日记。时间字段为 Unix 毫秒。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum DiaryEvent {
    /// 会话首行。
    SessionMeta {
        /// 会话 ID。
        session_id: String,
        /// 存储作用域。
        scope: SessionScope,
        /// 上游分叉位置。
        forked_from: Option<ForkOrigin>,
        /// 创建时间。
        created_at: i64,
    },
    /// 已脱敏的开聊快照，分叉和重启时沿用。
    SessionContext {
        /// 第二段提示的原始结构。
        snapshot: Value,
    },
    /// 玩家开启一个对话轮次。
    UserInput {
        /// 对话轮次 ID。
        turn_id: String,
        /// 玩家原话。
        text: String,
        /// 一键修复关联的进程运行 ID。
        attached_run_id: Option<String>,
        /// 创建时间。
        created_at: i64,
    },
    /// 模型思考过程。
    AssistantReasoning {
        /// 对话轮次 ID。
        turn_id: String,
        /// 思考正文。
        reasoning_content: String,
        /// 思考耗时（毫秒）。
        duration_ms: u64,
        /// 内容曾被脱敏。
        redacted: bool,
        /// 创建时间。
        created_at: i64,
    },
    /// 模型回复正文。
    AssistantText {
        /// 对话轮次 ID。
        turn_id: String,
        /// 回复正文。
        text: String,
        /// 供应商返回的用量。
        usage: Option<UsageStats>,
        /// 创建时间。
        created_at: i64,
    },
    /// 派发前已落盘的调用。
    ToolCall {
        /// 对话轮次 ID。
        turn_id: String,
        /// 供应商调用 ID。
        call_id: String,
        /// 原批次下标。
        call_index: usize,
        /// 点分工具名。
        tool_name: String,
        /// JSON 工具参数。
        arguments: Value,
        /// 创建时间。
        created_at: i64,
    },
    /// 调用结账结果。
    ToolResult {
        /// 对话轮次 ID。
        turn_id: String,
        /// 供应商调用 ID。
        call_id: String,
        /// 原批次下标。
        call_index: usize,
        /// 已结账状态。
        status: ToolResultStatus,
        /// 是否由工作台合成。
        synthetic: bool,
        /// 摘要或结构化结果。
        content: Value,
        /// 会话绑定的外置产物 ID。
        artifact_id: Option<String>,
        /// 创建时间。
        created_at: i64,
    },
    /// 已结束旧历史的工作记忆检查点。
    Compaction {
        /// 六项工作记忆。
        summary_card: WorkingMemoryCard,
        /// 归入摘要的最后一个逻辑事件序号（含）。
        compacted_through_seq: u64,
        /// 创建时间。
        created_at: i64,
    },
    /// 向玩家展示确认卡。
    FeedbackRequested {
        /// 卡片请求 ID。
        request_id: String,
        /// 对话轮次 ID。
        turn_id: String,
        /// 卡片类别。
        card_kind: String,
        /// 卡片载荷。
        payload: Value,
        /// 创建时间。
        created_at: i64,
    },
    /// 确认卡的最终决定。
    FeedbackResolved {
        /// 卡片请求 ID。
        request_id: String,
        /// 对话轮次 ID。
        turn_id: String,
        /// 玩家决定或合成结账。
        decision: FeedbackDecision,
        /// 玩家勾选的项目。
        selected_items: Option<Vec<String>>,
        /// 创建时间。
        created_at: i64,
    },
    /// 正式实例连续写入的撤回锚点。
    TurnSnapshotRef(TurnSnapshotRefRecord),
}

/// 定位会话文件，拒绝不合法的目录段与符号链接别名。
pub fn session_path(paths: &FsPaths, scope: &SessionScope, session_id: &str) -> DmcResult<PathBuf> {
    validate_id(session_id)?;
    let (root, relative) = match scope {
        SessionScope::Global => (
            &paths.app_dir,
            format!("global_sessions/{session_id}.jsonl"),
        ),
        SessionScope::Instance { instance_id } => {
            validate_id(instance_id)?;
            (
                &paths.data_root,
                format!("instances/{instance_id}/.dmc/sessions/{session_id}.jsonl"),
            )
        }
    };
    let physical = resolve_in_sandbox(root, &relative, SandboxAccessMode::CoreInternal)?;
    if root.canonicalize()?.join(relative) != physical {
        return Err(DmcError::sandbox_violation("会话路径包含链接别名"));
    }
    Ok(physical)
}

/// 串行化普通会话创建及分叉发布。
pub(crate) static SESSION_CREATION_LOCK: Mutex<()> = Mutex::new(());

static WRITERS: LazyLock<Mutex<BTreeSet<PathBuf>>> = LazyLock::new(Mutex::default);

/// 单写者会话日记。进程内写者登记随句柄释放。
#[derive(Debug)]
pub struct SessionDiary {
    file: File,
    path: PathBuf,
    redactor: Redactor,
    next_seq: u64,
    write_failed: bool,
}

impl SessionDiary {
    /// 创建新会话并写入封面。已有文件会导致创建失败。
    pub fn create(
        paths: &FsPaths,
        session_id: &str,
        scope: SessionScope,
        redactor: &Redactor,
    ) -> DmcResult<Self> {
        let path = session_path(paths, &scope, session_id)?;
        let _creation = SESSION_CREATION_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut diary = Self::create_at(&path, redactor)?;
        diary.append(&DiaryEvent::SessionMeta {
            session_id: session_id.to_owned(),
            scope,
            forked_from: None,
            created_at: now(),
        })?;
        Ok(diary)
    }

    /// 返回当前日记路径。
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 脱敏并追加一个事件，立即刷新后返回逻辑序号。
    pub fn append(&mut self, event: &DiaryEvent) -> DmcResult<u64> {
        if self.write_failed {
            return Err(DmcError::internal("会话日记写入中断，请重新打开后恢复"));
        }
        if matches!(event, DiaryEvent::SessionMeta { .. }) != (self.next_seq == 0) {
            return Err(DmcError::invalid_params("会话封面只能出现在第一行"));
        }
        let mut line = serde_json::to_vec(&redact_event(&self.redactor, event)?)?;
        line.push(b'\n');
        self.write_line(&line)?;
        let seq = self.next_seq;
        self.next_seq += 1;
        Ok(seq)
    }

    /// 排他创建指定路径的会话日记。
    pub(crate) fn create_at(path: &Path, redactor: &Redactor) -> DmcResult<Self> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)?;
        }
        Self::open(path, redactor, true)
    }

    /// 打开日记并登记唯一写者。
    pub(crate) fn open(path: &Path, redactor: &Redactor, create: bool) -> DmcResult<Self> {
        if !create && !fs::symlink_metadata(path)?.is_file() {
            return Err(DmcError::sandbox_violation("会话日记必须是普通文件"));
        }
        let mut options = OpenOptions::new();
        options.read(true).append(true).create_new(create);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options.open(path)?;
        let path = path.canonicalize()?;
        if !WRITERS.lock().expect("会话登记锁").insert(path.clone()) {
            return Err(DmcError::instance_busy("会话日记已有写者"));
        }
        Ok(Self {
            file,
            path,
            redactor: redactor.clone(),
            next_seq: 0,
            write_failed: false,
        })
    }

    /// 将日记已追加的关键状态同步到存储设备。
    pub(crate) fn sync_data(&self) -> DmcResult<()> {
        self.file.sync_data()?;
        Ok(())
    }

    /// 提供读取已登记日记句柄的入口。
    pub(crate) fn file(&mut self) -> &mut File {
        &mut self.file
    }

    /// 恢复日记序号，必要时封存末尾半行。
    pub(crate) fn resume_at(&mut self, seq: u64, torn_tail: bool) -> DmcResult<()> {
        self.next_seq = seq;
        if torn_tail {
            self.write_line(DISCARDED_TAIL)?;
        }
        Ok(())
    }

    fn write_line(&mut self, bytes: &[u8]) -> io::Result<()> {
        let result = self.file.write_all(bytes).and_then(|()| self.file.flush());
        self.write_failed = result.is_err();
        result
    }
}

impl Drop for SessionDiary {
    fn drop(&mut self) {
        WRITERS.lock().expect("会话登记锁").remove(&self.path);
    }
}

/// 封存半行所用的记录终止标记，合法 JSON 字符串不会包含该原始控制字符。
pub(crate) const DISCARDED_TAIL: &[u8] = b"\x1e\n";

/// 返回当前 Unix 毫秒时间。
pub(crate) fn now() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// 在保留日记协议结构的前提下脱敏事件。
pub(crate) fn redact_event(redactor: &Redactor, event: &DiaryEvent) -> DmcResult<Value> {
    let mut tree = serde_json::to_value(event)?;
    // 字段名和枚举标签属于固定协议，递归只清洗载荷及载荷的自定义键。
    if let Some(fields) = tree.as_object_mut() {
        for (key, value) in fields.iter_mut() {
            if matches!(key.as_str(), "type" | "decision" | "status") {
                continue;
            }
            if key == "scope" {
                if let Some(id) = value.get_mut("instance_id") {
                    redact_value(redactor, RedactionExit::SessionJsonl, id)?;
                }
            } else {
                if key == "content" && matches!(event, DiaryEvent::ToolResult { .. }) {
                    redact_value(redactor, RedactionExit::ToolResult, value)?;
                }
                redact_value(redactor, RedactionExit::SessionJsonl, value)?;
            }
        }
    }
    if let DiaryEvent::AssistantReasoning {
        reasoning_content,
        redacted,
        ..
    } = event
    {
        let masked = tree["reasoning_content"].as_str().unwrap_or_default();
        tree["redacted"] = Value::Bool(*redacted || masked != reasoning_content);
    }
    Ok(tree)
}

mod redaction;
/// 按指定出口脱敏结构化 JSON。
pub(crate) use redaction::redact_value;
