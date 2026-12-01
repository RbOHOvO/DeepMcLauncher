//! Reconstruct branch-owned clones and bounded repair evidence from ordered, settled calls.

mod failure;

use std::collections::{BTreeMap, VecDeque};

use dmc_core::{AppCore, DmcResult};
use serde::Serialize;
use serde_json::{json, Value};

use self::failure::FailedAttempt;
use crate::compaction::visit_settled;
use crate::diary::{DiaryEvent, ToolResultStatus};

const FAILURE_LIMIT: usize = 30;
const TAIL_CLONES: usize = 4;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct BisectPointer {
    campaign_id: String,
    revision: u64,
    trial_id: Option<String>,
    phase: String,
    remaining_count: usize,
}

impl BisectPointer {
    fn from_result(content: &Value) -> Option<Self> {
        Some(Self {
            campaign_id: content["campaign_id"].as_str()?.to_owned(),
            revision: content["revision"].as_u64()?,
            trial_id: content["current_trial"]["trial_id"]
                .as_str()
                .map(str::to_owned),
            phase: content["phase"].as_str()?.to_owned(),
            remaining_count: usize::try_from(content["remaining_count"].as_u64()?).ok()?,
        })
    }
}

#[derive(Default)]
pub(super) struct RepairFacts {
    /// Ordered by successful creation, oldest first.
    clones: Vec<(String, String)>,
    failures: VecDeque<FailedAttempt>,
    had_clone: bool,
    /// First event after the last complete batch in this writer-verified history.
    closed: usize,
    history_revision: u64,
    campaigns: BTreeMap<String, BisectPointer>,
}

pub(super) fn branch_start(events: &[DiaryEvent]) -> usize {
    match events.first() {
        Some(DiaryEvent::SessionMeta {
            forked_from: Some(origin),
            ..
        }) => usize::try_from(origin.from_seq)
            .unwrap_or(usize::MAX)
            .saturating_add(1),
        _ => 0,
    }
}

/// Only creation on this branch grants authority. An attached run is evidence only.
pub(crate) fn branch_clones(events: &[DiaryEvent]) -> BTreeMap<String, String> {
    let branch = branch_start(events);
    let mut facts = RepairFacts::default();
    let closed = visit_settled(events, |origin, result| {
        if origin < branch {
            return;
        }
        if let (
            DiaryEvent::ToolCall {
                tool_name,
                arguments,
                ..
            },
            DiaryEvent::ToolResult {
                status: ToolResultStatus::Ok,
                content,
                ..
            },
        ) = (&events[origin], result)
        {
            facts.update_clones(tool_name, arguments, content);
        }
    });
    if closed.is_none() {
        return BTreeMap::new();
    }
    facts.clones.into_iter().collect()
}

impl RepairFacts {
    pub(super) fn from_closed_events(events: &[DiaryEvent]) -> Self {
        let mut facts = Self::default();
        facts.refresh(events);
        facts
    }

    pub(super) fn refresh_verified(&mut self, events: &[DiaryEvent], revision: u64) {
        if revision != self.history_revision || self.closed > events.len() {
            *self = Self::default();
            self.history_revision = revision;
        }
        self.refresh(events);
    }

    /// Advance only over new entries in the same append-only session. Leave unfinished
    /// batches at the cursor until all results arrive, so they can never authorize a clone.
    pub(super) fn refresh(&mut self, events: &[DiaryEvent]) {
        let start = self.closed;
        let branch = branch_start(events);
        let closed = visit_settled(&events[start..], |offset, result| {
            let origin = start + offset;
            if let DiaryEvent::ToolCall {
                tool_name,
                arguments,
                ..
            } = &events[origin]
            {
                self.settle(origin >= branch, tool_name, arguments, result);
            }
        });
        if let Some(count) = closed {
            self.closed = start + count;
        } else {
            *self = Self::default();
        }
    }

    /// Apply an already validated, successful, branch-local lifecycle result.
    fn update_clones(&mut self, name: &str, args: &Value, content: &Value) {
        match name {
            "instance.clone" => {
                if let (Some(id), Some(instance)) = (
                    content["clone_id"].as_str(),
                    content["source_instance_id"].as_str(),
                ) {
                    self.clones.push((id.to_owned(), instance.to_owned()));
                }
            }
            "instance.apply_clone" | "instance.discard_clone" => {
                if let Some(id) = args["clone_id"].as_str() {
                    self.clones.retain(|(active, _)| active != id);
                    self.campaigns.remove(id);
                }
            }
            _ => {}
        }
    }

    fn settle(&mut self, owned: bool, name: &str, args: &Value, result: &DiaryEvent) {
        let DiaryEvent::ToolResult {
            status,
            content,
            artifact_id,
            ..
        } = result
        else {
            return;
        };
        self.had_clone |= name == "instance.clone" && *status == ToolResultStatus::Ok;
        if owned && *status == ToolResultStatus::Ok {
            self.update_clones(name, args, content);
            if name == "mod.bisect" {
                self.update_campaign(args, content);
            }
        }
        let Some(failure) =
            FailedAttempt::from_result(name, args, status, content, artifact_id.as_deref())
        else {
            return;
        };
        if !self.failures.contains(&failure) {
            if self.failures.len() == FAILURE_LIMIT {
                self.failures.pop_front();
            }
            self.failures.push_back(failure);
        }
    }

    fn update_campaign(&mut self, args: &Value, content: &Value) {
        let Some(id) = args["clone_id"].as_str() else {
            return;
        };
        if !self.clones.iter().any(|(active, _)| active == id) {
            return;
        }
        if let Some(pointer) = BisectPointer::from_result(content) {
            self.campaigns.insert(id.to_owned(), pointer);
        } else if content["phase"] == "idle" {
            self.campaigns.remove(id);
        }
    }

    pub(super) fn focus(&self, instance: Option<&str>) -> Option<String> {
        self.clones
            .iter()
            .rev()
            .find(|(_, source)| instance.is_none_or(|id| source == id))
            .map(|(id, _)| id.clone())
    }

    pub(super) fn owned_ids(
        &self,
        instance_id: Option<&str>,
    ) -> std::collections::BTreeSet<String> {
        self.clones
            .iter()
            .filter(|(_, source)| Some(source.as_str()) == instance_id)
            .map(|(id, _)| id.clone())
            .collect()
    }

    pub(super) fn failures(&self) -> DmcResult<Vec<String>> {
        Ok(self
            .failures
            .iter()
            .map(serde_json::to_string)
            .collect::<Result<_, _>>()?)
    }

    /// Resolve current metadata under core's clone lock before telling the model what survives.
    pub(super) async fn live_tail(&self, core: &AppCore, session: &str) -> Option<String> {
        let mut live = Vec::new();
        // Prioritize an active campaign when many independent clones are still open.
        let recent = || self.clones.iter().rev();
        let candidates = recent()
            .filter(|(id, _)| self.campaigns.contains_key(id))
            .chain(recent().filter(|(id, _)| !self.campaigns.contains_key(id)));
        for (id, source) in candidates.take(TAIL_CLONES) {
            let data_root = core.paths().ok()?.data_root.clone();
            let cid = id.clone();
            let source = source.clone();
            if crate::blocking::run(move || {
                dmc_core::mc::clones::clone_root_for_instance(&data_root, &source, &cid).map(|_| ())
            })
            .await
            .is_err()
            {
                continue;
            }

            let Ok(view) = core.bisect_status(id).await else {
                continue;
            };
            let campaign = match (view.campaign_id, view.owner) {
                (Some(campaign_id), Some(owner))
                    if owner.session_id == session && owner.branch_id == session =>
                {
                    Some(json!({
                        "campaign_id":campaign_id,"revision":view.revision,"phase":view.phase,
                        "trial_id":view.current_trial.map(|trial| trial.trial_id),
                        "remaining_count":view.remaining_suspects.len()
                    }))
                }
                (None, None) => None,
                _ => continue,
            };
            live.push(json!({"clone_id":id,"bisect":campaign}));
        }
        self.had_clone.then(|| {
            format!(
                "当前分支已核实的副本（最近 {} 个）\n{}",
                TAIL_CLONES,
                Value::Array(live)
            )
        })
    }
}

#[cfg(test)]
#[path = "repair_facts_tests.rs"]
mod tests;
