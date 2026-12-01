//! Extract bounded, redacted diagnostic families from the same evidence window as crash analysis.

mod record;

use std::collections::{btree_map::Entry, BTreeMap, BTreeSet};
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::{instance_root, sources, write_redacted_lines, ANALYSIS_LIMIT};
use crate::security::{RedactionExit::ToolResult, Redactor};
use crate::{ActiveRunRecord, DmcResult};
use record::{clipped, log_body, Record, SignatureCache};

const GROUP_LIMIT: usize = 32;
const MAX_CAPTURED_GROUPS: usize = 256;

/// Line numbers are one-based in the decoded evidence window of the representative source.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogDiagnosticGroup {
    pub kind: String,
    pub signature: String,
    pub count: usize,
    pub sources: Vec<String>,
    pub first_line: usize,
    pub last_line: usize,
    pub sample: String,
    /// Ordered failure classes/messages, retaining the deepest cause on long traces.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cause_chain: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub frames: Vec<String>,
    /// Phase, config/mixin and target tokens present in this Mixin diagnostic.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mixin_context: Vec<String>,
}

/// A bounded projection, including information lost to source and output limits.
#[derive(Clone, Debug, Default)]
pub struct GroupedDiagnostics {
    pub groups: Vec<LogDiagnosticGroup>,
    pub omitted_group_count: usize,
    pub partial: bool,
    pub reached_milestone: Option<String>,
}

fn rank(kind: &str) -> usize {
    match kind {
        "mixin" => 0,
        "exception" | "native" => 1,
        "tick" => 2,
        _ => 3,
    }
}

#[derive(Default)]
struct Accumulator {
    groups: BTreeMap<[u8; 32], LogDiagnosticGroup>,
    omitted: BTreeSet<[u8; 32]>,
    partial: bool,
    milestone: Option<String>,
}

struct SourceCount<'a> {
    count: usize,
    first: usize,
    last: usize,
    message: &'a str,
}

impl Accumulator {
    fn scan(&mut self, path: String, text: &str, tracked: bool) {
        let mut local = BTreeMap::new();
        let mut signatures = SignatureCache::default();
        let mut rec: Option<Record<'_>> = None;
        let mut lowercase = String::new();
        for (index, line) in text.lines().enumerate() {
            let at = index + 1;
            let body = log_body(line);
            if tracked && self.milestone.is_none() && title_screen_ready(line, body) {
                self.milestone = Some("title_screen".into());
            }
            if rec.as_mut().is_some_and(|rec| rec.continuation(line, at)) {
                continue;
            }
            if let Some(r) = rec.take() {
                self.record(&path, r, &mut signatures, &mut local);
            }
            rec = Record::start(line, body, at, &mut lowercase);
        }
        if let Some(r) = rec {
            self.record(&path, r, &mut signatures, &mut local);
        }
        self.merge_source(local);
    }

    fn record<'a>(
        &mut self,
        path: &str,
        r: Record<'a>,
        signatures: &mut SignatureCache,
        local: &mut BTreeMap<[u8; 32], SourceCount<'a>>,
    ) {
        let sig = signatures.digest(&r);
        let vacant = match local.entry(sig) {
            Entry::Occupied(mut entry) => {
                let seen = entry.get_mut();
                seen.count += 1;
                seen.last = r.last;
                return;
            }
            Entry::Vacant(entry) => entry,
        };
        if self.groups.len() >= MAX_CAPTURED_GROUPS && !self.groups.contains_key(&sig) {
            self.omitted.insert(sig);
            return;
        }
        let group = self
            .groups
            .entry(sig)
            .or_insert_with(|| LogDiagnosticGroup {
                kind: r.kind.into(),
                signature: hex::encode(sig),
                count: 0,
                sources: Vec::new(),
                first_line: r.first,
                last_line: r.last,
                sample: String::new(),
                cause_chain: r.causes,
                frames: r.frames.iter().map(|s| clipped(s)).collect(),
                mixin_context: r.mixin,
            });
        group.sources.push(path.to_owned());
        vacant.insert(SourceCount {
            count: 1,
            first: r.first,
            last: r.last,
            message: r.message,
        });
    }

    fn merge_source(&mut self, local: BTreeMap<[u8; 32], SourceCount<'_>>) {
        // Game and launcher logs can mirror each other. Use the largest single-source
        // count and keep its location first so the sample and line offsets agree.
        for (sig, seen) in local {
            let group = self.groups.get_mut(&sig).expect("retained source group");
            if seen.count > group.count {
                group.count = seen.count;
                group.first_line = seen.first;
                group.last_line = seen.last;
                group.sample = clipped(seen.message);
                group.sources.rotate_right(1);
            }
        }
    }

    fn result(self) -> GroupedDiagnostics {
        let mut groups: Vec<_> = self.groups.into_values().collect();
        groups.sort_by(|a, b| {
            (rank(&a.kind), std::cmp::Reverse(a.count), &a.signature).cmp(&(
                rank(&b.kind),
                std::cmp::Reverse(b.count),
                &b.signature,
            ))
        });
        let omitted_group_count = self.omitted.len() + groups.len().saturating_sub(GROUP_LIMIT);
        groups.truncate(GROUP_LIMIT);
        GroupedDiagnostics {
            groups,
            omitted_group_count,
            partial: self.partial || omitted_group_count > 0,
            reached_milestone: self.milestone,
        }
    }
}

// Only an explicit readiness message from the tracked run proves a milestone.
fn title_screen_ready(line: &str, body: &str) -> bool {
    if line.contains("/ERROR]") || line.contains("/WARN]") {
        return false;
    }
    let message = body.trim_start_matches([':', ' ']).trim_end_matches('.');
    [
        "main menu ready",
        "reached title screen",
        "title screen initialized",
    ]
    .iter()
    .any(|marker| message.eq_ignore_ascii_case(marker))
}

/// Read and redact bounded report/log windows after the caller validates the run's target.
pub fn diagnostic_groups(
    root: &Path,
    run: Option<&ActiveRunRecord>,
    redactor: &Redactor,
) -> DmcResult<GroupedDiagnostics> {
    collect(root, run, redactor, false)
}

/// Use the run-owned stdout/stderr log for automatic trial decisions. Time-adjacent
/// latest.log and crash reports remain available to preflight for player inspection.
pub(crate) fn trial_groups(
    root: &Path,
    run: &ActiveRunRecord,
    redactor: &Redactor,
) -> DmcResult<GroupedDiagnostics> {
    collect(root, Some(run), redactor, true)
}

fn collect(
    root: &Path,
    run: Option<&ActiveRunRecord>,
    redactor: &Redactor,
    tracked_only: bool,
) -> DmcResult<GroupedDiagnostics> {
    let root = instance_root(root)?;
    let mut acc = Accumulator::default();
    let mut saw_file = false;
    for source in sources(&root, run.map(|r| r.run_id.as_str()), run, 1, 1)? {
        let tracked = source.path.starts_with(".dmc/game_logs");
        if tracked_only && !tracked {
            continue;
        }
        let Some(file) = source.open(&root)? else {
            continue;
        };
        saw_file = true;
        acc.partial |= file.metadata()?.len() > ANALYSIS_LIMIT;
        let mut text = Vec::new();
        write_redacted_lines(
            file,
            &mut text,
            ANALYSIS_LIMIT,
            source.tail,
            redactor,
            ToolResult,
        )?;
        let text = String::from_utf8_lossy(&text);
        acc.partial |= text.contains("<REDACTED:binary_or_unrecognized_encoding_omitted>")
            || text.contains("<REDACTED:oversized_line>");
        let path = source.path.to_string_lossy().replace('\\', "/");
        acc.scan(redactor.redact_for_exit(ToolResult, &path), &text, tracked);
    }
    acc.partial |= !saw_file;
    Ok(acc.result())
}

#[cfg(test)]
#[path = "log_groups_tests.rs"]
mod tests;
