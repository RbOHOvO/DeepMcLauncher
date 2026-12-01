//! 按已结账的批次执行工具轮数上限，并在相同失败连续出现时提前停止。

use dmc_core::DmcResult;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::tools::canonical_json;

/// 停止分派下一轮工具的原因。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoopStopReason {
    /// 达到本任务获准的工具轮数。
    SoftTurnLimit,
    /// 连续四轮相同工具、参数和错误。
    NoProgressEarlyStop,
}

/// 一次工具失败，用来比较跨轮进展。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolFailure {
    tool_name: String,
    canonical_args_sha256: String,
    error_code: String,
}

impl ToolFailure {
    /// 根据规范化参数和错误码生成用于对比的失败记录。
    pub fn new(tool_name: &str, arguments: Value, error_code: &str) -> DmcResult<Self> {
        let bytes = serde_json::to_vec(&canonical_json(arguments))?;
        Ok(Self {
            tool_name: tool_name.to_owned(),
            canonical_args_sha256: hex::encode(Sha256::digest(bytes)),
            error_code: error_code.to_owned(),
        })
    }
}

/// 每个任务独立的工具轮数与无进展保护。
#[derive(Clone, Debug)]
pub struct LoopGuard {
    soft_turn_limit: usize,
    turns_used: usize,
    calls_used: usize,
    last_failure: Option<ToolFailure>,
    consecutive_failures: usize,
}

impl Default for LoopGuard {
    fn default() -> Self {
        Self::new(60)
    }
}

impl LoopGuard {
    /// 采用自定义软轮数上限创建任务守卫。
    pub fn new(soft_turn_limit: usize) -> Self {
        Self {
            soft_turn_limit,
            turns_used: 0,
            calls_used: 0,
            last_failure: None,
            consecutive_failures: 0,
        }
    }

    /// 记录已经结账的一整轮，传入本轮可用于判定无进展的失败。
    pub fn record_tool_turn(&mut self, failure: Option<ToolFailure>) -> Option<LoopStopReason> {
        self.record_batch(1, failure)
    }

    /// Check a whole proposed batch before its first journal entry.
    pub(crate) fn admits(&self, calls: usize) -> bool {
        self.turns_used < self.soft_turn_limit
            && calls <= self.soft_turn_limit.saturating_sub(self.calls_used)
    }

    pub(crate) fn record_batch(
        &mut self,
        calls: usize,
        failure: Option<ToolFailure>,
    ) -> Option<LoopStopReason> {
        self.calls_used = self.calls_used.saturating_add(calls);
        self.turns_used = self.turns_used.saturating_add(1);
        self.consecutive_failures = match &failure {
            None => 0,
            Some(_) if failure == self.last_failure => self.consecutive_failures.saturating_add(1),
            Some(_) => 1,
        };
        self.last_failure = failure;
        self.stop_reason()
    }

    /// 在分派前查看是否已暂停。
    pub fn stop_reason(&self) -> Option<LoopStopReason> {
        if self.consecutive_failures >= 4 {
            Some(LoopStopReason::NoProgressEarlyStop)
        } else if self.turns_used >= self.soft_turn_limit || self.calls_used >= self.soft_turn_limit
        {
            Some(LoopStopReason::SoftTurnLimit)
        } else {
            None
        }
    }

    /// 玩家明确批准后，增加任务剩余工具轮数并开启新的进展观察段。
    pub fn grant_extra_turns(&mut self, turns: usize) {
        if turns > 0 {
            self.soft_turn_limit = self.soft_turn_limit.saturating_add(turns);
            self.last_failure = None;
            self.consecutive_failures = 0;
        }
    }
}
