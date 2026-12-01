//! DSH 缓存友好前缀复放压缩：复用会话完整热前缀与同一推理深度生成 6 字段工作记忆卡，离线或解析失败自动回退。

use std::{borrow::Cow, time::Duration};

use dmc_core::security::RedactionExit;
use dmc_core::{AiProfileMeta, AppCore, DmcError, DmcResult, ErrorCode, RedactedSecret};
use tokio_util::sync::CancellationToken;

use crate::compaction::WorkingMemoryCard;
use crate::diary::{DiaryEvent, SessionScope};
use crate::llm::{ChatTurn, LlmClient};
use crate::prompt::{Prompt, ReasoningEffort};

use super::memory;

const COMPACTION_TIMEOUT_SECS: u64 = 25;
const COMPACTION_PROMPT: &str = "请将本会话较早历史浓缩为严格 JSON 对象（禁止输出 Markdown 代码块以外的解释），必须包含且仅包含以下 6 个字段：\
{\"current_instance\": string|null, \"active_clone\": string|null, \"active_runs\": string[], \
\"core_problem_and_inspection\": \"核心问题、已查明的崩溃根因与体检结论（<=500字）\", \
\"tried_and_failed\": [\"已尝试且失败的方案与报错\"], \
\"next_plan\": \"下一步最直接的行动计划（<=300字）\"}";

/// 前缀复放压缩参数包（收拢 `run_turn` 调用入参）。
pub(super) struct CompactArgs<'a> {
    pub(super) core: &'a AppCore,
    pub(super) client: &'a LlmClient,
    pub(super) profile: &'a AiProfileMeta,
    pub(super) api_key: Option<&'a RedactedSecret>,
    pub(super) prompt: &'a Prompt,
    pub(super) session_id: &'a str,
    pub(super) turn_id: &'a str,
    pub(super) events: &'a [DiaryEvent],
    pub(super) scope: &'a SessionScope,
    pub(super) keep_recent_turns: usize,
    pub(super) effort: ReasoningEffort,
    pub(super) cancel: &'a CancellationToken,
}

/// 通过参数包执行前缀复放压缩。
pub(super) async fn compact_with_args(args: CompactArgs<'_>) -> DmcResult<Option<DiaryEvent>> {
    compact_with_prefix_replay(
        args.core,
        args.client,
        args.profile,
        args.api_key,
        args.prompt,
        args.session_id,
        args.turn_id,
        args.events,
        args.scope,
        args.keep_recent_turns,
        args.effort,
        args.cancel,
    )
    .await
}

/// 尝试通过前缀复放命中服务端 KV 缓存生成工作记忆卡；不可用或失败时无缝回退到本地确定性提取。
#[allow(clippy::too_many_arguments)]
pub(crate) async fn compact_with_prefix_replay(
    core: &AppCore,
    client: &LlmClient,
    profile: &AiProfileMeta,
    api_key: Option<&RedactedSecret>,
    prompt: &Prompt,
    session_id: &str,
    turn_id: &str,
    events: &[DiaryEvent],
    scope: &SessionScope,
    keep_recent_turns: usize,
    effort: ReasoningEffort,
    cancel: &CancellationToken,
) -> DmcResult<Option<DiaryEvent>> {
    // 先检查是否有足够历史可压缩，避免无意义的模型请求。
    let fallback = {
        let core = core.clone();
        let events = events.to_vec();
        let scope = scope.clone();
        crate::blocking::run(move || memory::compact_now(&core, &events, &scope, keep_recent_turns))
            .await?
    };
    let Some(mut fallback_event) = fallback else {
        return Ok(None);
    };
    if cancel.is_cancelled() {
        return Err(DmcError::cancelled("已取消上下文压缩。"));
    }
    let DiaryEvent::Compaction {
        compacted_through_seq,
        ..
    } = &fallback_event
    else {
        return Err(DmcError::internal("缺少压缩边界。"));
    };
    let cut = *compacted_through_seq as usize + 1;
    let mut history = Cow::Borrowed(&events[..cut]);
    // A previous checkpoint may have been appended after the new historical cutoff.
    // Keep it so the summarizer reuses the same frozen prefix and prior diagnosis.
    if let Some(old) = events[cut..]
        .iter()
        .rev()
        .find(|e| matches!(e, DiaryEvent::Compaction { .. }))
    {
        history.to_mut().push(old.clone());
    }
    let turn = ChatTurn {
        session_id,
        turn_id,
        diary_events: &history,
        goal_progress: None,
    };
    let llm_result = tokio::time::timeout(
        Duration::from_secs(COMPACTION_TIMEOUT_SECS),
        client.complete_prefix_replay(
            profile,
            api_key,
            prompt,
            &turn,
            effort,
            COMPACTION_PROMPT,
            cancel,
        ),
    )
    .await;
    let raw = match llm_result {
        Ok(Ok(raw)) => raw,
        Ok(Err(err)) if err.code == ErrorCode::Cancelled => return Err(err),
        _ if cancel.is_cancelled() => return Err(DmcError::cancelled("已取消上下文压缩。")),
        _ => return Ok(Some(fallback_event)),
    };
    if cancel.is_cancelled() {
        return Err(DmcError::cancelled("已取消上下文压缩。"));
    }
    if let (Some(model), DiaryEvent::Compaction { summary_card, .. }) =
        (parse_memory_card(&raw), &mut fallback_event)
    {
        merge_prose(core, summary_card, model);
    }
    Ok(Some(fallback_event))
}

fn parse_memory_card(raw: &str) -> Option<WorkingMemoryCard> {
    let trimmed = raw.trim();
    if let Ok(card) = serde_json::from_str::<WorkingMemoryCard>(trimmed) {
        return Some(card);
    }
    let start = trimmed.find('{')?;
    let end = trimmed.rfind('}')?;
    if end <= start {
        return None;
    }
    serde_json::from_str::<WorkingMemoryCard>(&trimmed[start..=end]).ok()
}

pub(super) fn merge_prose(
    core: &AppCore,
    checkpoint: &mut WorkingMemoryCard,
    model: WorkingMemoryCard,
) {
    let redactor = core.redactor();
    checkpoint.core_problem_and_inspection = redactor
        .redact_for_exit(
            RedactionExit::SessionJsonl,
            &model.core_problem_and_inspection,
        )
        .chars()
        .take(600)
        .collect();
    checkpoint.next_plan = redactor
        .redact_for_exit(RedactionExit::SessionJsonl, &model.next_plan)
        .chars()
        .take(400)
        .collect();
}
