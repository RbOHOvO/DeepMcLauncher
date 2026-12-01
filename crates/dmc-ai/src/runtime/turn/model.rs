//! Prepare each model step from the frozen prompt and compact only at closed boundaries.

use std::time::{Duration, Instant};

use dmc_core::{AiProfileMeta, AppCore, DmcResult, ErrorCode, RedactedSecret};
use tokio_util::sync::CancellationToken;

use crate::compaction::{should_compact, KEEP_RECENT_USER_TURNS};
use crate::diary::{now, DiaryEvent, SessionDiary, SessionScope};
use crate::llm::{ChatCompletion, ChatTurn, LlmClient, UsageStats};
use crate::llm_sse::StreamToolCall;
use crate::prompt::{Prompt, ReasoningEffort};
use crate::runtime::{compaction_llm, memory};

pub(super) struct TurnModel<'a> {
    pub core: &'a AppCore,
    pub profile: AiProfileMeta,
    pub key: Option<RedactedSecret>,
    pub client: LlmClient,
    pub prompt: Prompt,
    pub scope: &'a SessionScope,
    pub effort: ReasoningEffort,
    pub cancel: &'a CancellationToken,
}

pub(super) enum ModelStep {
    Checkpoint(DiaryEvent),
    Reply(ChatCompletion, Duration),
    Cancelled,
}

impl TurnModel<'_> {
    pub(super) async fn next_step(
        &self,
        turn: &ChatTurn<'_>,
        summary_only: bool,
        last_prompt_tokens: Option<usize>,
    ) -> DmcResult<ModelStep> {
        let prepared = self.client.prepare_step_with_effort(
            &self.profile,
            self.key.as_ref(),
            &self.prompt,
            turn,
            summary_only,
            self.effort,
        )?;
        let input = prepared.input_tokens();
        if should_compact(
            last_prompt_tokens.unwrap_or_default().max(input),
            self.profile.context_window as usize,
        ) {
            match self.compact(turn).await {
                Ok(Some(checkpoint)) => return Ok(ModelStep::Checkpoint(checkpoint)),
                Ok(None) => {}
                Err(e) if e.code == ErrorCode::Cancelled => return Ok(ModelStep::Cancelled),
                Err(e) => return Err(e),
            }
        }
        let started = Instant::now();
        match self
            .client
            .stream_prepared_step(
                &self.profile,
                self.key.as_ref(),
                &self.prompt,
                turn,
                self.cancel,
                summary_only,
                self.effort,
                Some(prepared),
            )
            .await
        {
            Ok(reply) => Ok(ModelStep::Reply(reply, started.elapsed())),
            Err(e) if e.code == ErrorCode::Cancelled => Ok(ModelStep::Cancelled),
            Err(e) => Err(e),
        }
    }

    async fn compact(&self, turn: &ChatTurn<'_>) -> DmcResult<Option<DiaryEvent>> {
        compaction_llm::compact_with_args(compaction_llm::CompactArgs {
            core: self.core,
            client: &self.client,
            profile: &self.profile,
            api_key: self.key.as_ref(),
            prompt: &self.prompt,
            session_id: turn.session_id,
            turn_id: turn.turn_id,
            events: turn.diary_events,
            scope: self.scope,
            keep_recent_turns: KEEP_RECENT_USER_TURNS,
            effort: self.effort,
            cancel: self.cancel,
        })
        .await
    }
}

pub(super) fn progress(
    events: &[DiaryEvent],
    live: Option<String>,
    summary_only: bool,
) -> Option<String> {
    let goal = if summary_only {
        Some("玩家已结束工具执行。总结目前结论、已提交项和待验证项。".to_owned())
    } else {
        memory::goal_progress(events)
    };
    match (goal, live) {
        (Some(goal), Some(clones)) => Some(format!("{goal}\n{clones}")),
        (goal, clones) => goal.or(clones),
    }
}

#[derive(Default)]
pub(super) struct ReplyHistory {
    pub text: String,
    pub incomplete: Option<crate::runtime::RunTurnStatus>,
    pub usage: Vec<UsageStats>,
    pub last_prompt_tokens: Option<usize>,
}

impl ReplyHistory {
    pub(super) fn record(
        &mut self,
        diary: &mut SessionDiary,
        turn_id: &str,
        completion: ChatCompletion,
        duration: Duration,
    ) -> DmcResult<Vec<StreamToolCall>> {
        let response = completion.response;
        self.incomplete = response.incomplete_text().map(|(status, _)| status);
        if let Some(reported) = response
            .usage
            .as_ref()
            .filter(|u| u.prompt_tokens > 0)
            .and_then(|u| usize::try_from(u.prompt_tokens).ok())
        {
            self.last_prompt_tokens = Some(reported);
        }
        if !response.reasoning_content.is_empty() {
            diary.append(&DiaryEvent::AssistantReasoning {
                turn_id: turn_id.to_owned(),
                reasoning_content: response.reasoning_content,
                duration_ms: u64::try_from(duration.as_millis()).unwrap_or(u64::MAX),
                redacted: completion.reasoning_redacted,
                created_at: now(),
            })?;
        }
        self.text = response.text;
        self.usage.extend(response.usage.clone());
        diary.append(&DiaryEvent::AssistantText {
            finish_reason: response.finish_reason,
            turn_id: turn_id.to_owned(),
            text: self.text.clone(),
            usage: response.usage,
            created_at: now(),
        })?;
        Ok(response.tool_calls)
    }
}

#[cfg(test)]
#[path = "model_tests.rs"]
mod tests;
