//! Parse diagnostic records and compute their stable, normalized signatures.

use super::super::FRAMEWORKS;
use regex::Regex;
use sha2::{Digest, Sha256};
use std::sync::LazyLock;

const SAMPLE_CHARS: usize = 384;

pub(super) struct Record<'a> {
    body: &'a str,
    pub(super) kind: &'static str,
    pub(super) message: &'a str,
    pub(super) mixin: Vec<String>,
    pub(super) causes: Vec<String>,
    pub(super) frames: Vec<&'a str>,
    pub(super) first: usize,
    pub(super) last: usize,
}

static PREFIX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(?:\[\d{1,4}[-0-9:. T,]+\]\s*)?(?:\[[^\]]+/(?:TRACE|DEBUG|INFO|WARN|ERROR|FATAL)\]\s*)?",
    )
    .unwrap()
});

static EXCEPTION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b([\w.$]+(?:Exception|Error|Throwable)|Exception|Throwable)\b(?:\s*:\s*(.*))?")
        .unwrap()
});
static VOLATILE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:worker|thread|pool)(?:[- #]\d+)+|\b\d\d:\d\d:\d\d(?:[.,]\d+)?|[-+]?\b\d+(?:\.\d+)?\b").unwrap()
});
static MIXIN_PARTS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b[\w.$+-]+\.json(?::[\w.$]+)?|(?:->|\btarget(?: class)?[\s:=]+|\bduring phase\s+|\bphase[\s:=]+|\bapplying\s+|\bfrom mod\s+|\bto\s+)[\s\[]*[\w.$/]+|\b(?:PREINIT|DEFAULT|INIT|APPLY|PREPARE|INJECT)\b").unwrap()
});

pub(super) fn clipped(text: &str) -> String {
    text.chars().take(SAMPLE_CHARS).collect()
}

impl<'a> Record<'a> {
    pub(super) fn start(
        line: &'a str,
        body: &'a str,
        at: usize,
        lower: &mut String,
    ) -> Option<Self> {
        lower.clear();
        lower.push_str(body);
        lower.make_ascii_lowercase();
        let kind = if lower.contains("mixin")
            && ["failed", "error", "exception"]
                .iter()
                .any(|s| lower.contains(s))
        {
            "mixin"
        } else if lower.contains("tick")
            && (lower.contains("error")
                || lower.contains("exception")
                || lower.contains("ticking ")
                || line.contains("/ERROR"))
        {
            "tick"
        } else if EXCEPTION.is_match(body) {
            "exception"
        } else if lower.contains("sigsegv") || lower.contains("exception_access_violation") {
            "native"
        } else if line.contains("/ERROR]")
            || line.contains("/FATAL]")
            || lower.starts_with("error:")
        {
            "error"
        } else {
            return None;
        };
        let mut rec = Self {
            kind,
            message: line,
            body,
            first: at,
            last: at,
            causes: Vec::new(),
            frames: Vec::new(),
            mixin: Vec::new(),
        };
        rec.details(line);
        Some(rec)
    }

    fn details(&mut self, line: &str) {
        if self.kind == "mixin" {
            self.mixin.extend(
                MIXIN_PARTS
                    .find_iter(line)
                    .take(16usize.saturating_sub(self.mixin.len()))
                    .map(|m| clipped(m.as_str())),
            );
        }
        if let Some(cause) = EXCEPTION.find(line) {
            // Retain the outer chain and the deepest observed cause even on long traces.
            if self.causes.len() == 8 {
                self.causes.pop();
            }
            let cause = clipped(cause.as_str());
            self.causes.push(if self.kind == "tick" {
                VOLATILE.replace_all(&cause, "#").into_owned()
            } else {
                cause
            });
        }
    }

    pub(super) fn continuation(&mut self, line: &'a str, at: usize) -> bool {
        let trimmed = line.trim();
        if let Some(frame) = trimmed.strip_prefix("at ") {
            let method = frame
                .split('(')
                .next()
                .unwrap_or(frame)
                .rsplit('/')
                .next()
                .unwrap_or("");
            if !FRAMEWORKS.iter().any(|prefix| method.starts_with(prefix)) && self.frames.len() < 3
            {
                self.frames.push(method);
            }
        } else if trimmed.starts_with("Caused by:")
            || trimmed.starts_with("Suppressed:")
            || (self.causes.is_empty() && !line.starts_with('[') && EXCEPTION.is_match(trimmed))
        {
            self.details(trimmed);
        } else if !trimmed.starts_with("... ") {
            return false;
        }
        self.last = at;
        true
    }
}

/// PREFIX always matches at the start, including an empty match for plain text.
pub(super) fn log_body(line: &str) -> &str {
    if !line.starts_with('[') {
        return line;
    }
    &line[PREFIX.find(line).expect("optional log prefix").end()..]
}

/// Reuse the serialized signature and its digest across consecutive equivalent records.
/// The JSON tuple is part of the persisted bisect signature format.
#[derive(Default)]
pub(super) struct SignatureCache {
    header: String,
    current: Vec<u8>,
    previous: Vec<u8>,
    digest: [u8; 32],
}

impl SignatureCache {
    pub(super) fn digest(&mut self, r: &Record<'_>) -> [u8; 32] {
        let logger = r
            .body
            .strip_prefix('[')
            .and_then(|s| s.split_once(']'))
            .map_or("", |(logger, _)| logger);
        self.header.clear();
        if r.kind != "exception" && (r.kind != "mixin" || r.mixin.is_empty()) {
            let body = r.body.trim_start_matches([':', ' ']);
            let mut end = 0;
            for span in VOLATILE.find_iter(body) {
                self.header.push_str(&body[end..span.start()]);
                self.header.push('#');
                end = span.end();
            }
            self.header.push_str(&body[end..]);
        }
        self.current.clear();
        let parts = (r.kind, logger, &self.header, &r.mixin, &r.causes, &r.frames);
        serde_json::to_writer(&mut self.current, &parts).expect("string fields");
        if self.current != self.previous {
            self.digest = Sha256::digest(&self.current).into();
            std::mem::swap(&mut self.current, &mut self.previous);
        }
        self.digest
    }
}
