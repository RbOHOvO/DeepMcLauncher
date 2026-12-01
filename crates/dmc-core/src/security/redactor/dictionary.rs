//! Build and atomically publish the shared longest-match secret dictionary.

use crate::error::{DmcError, DmcResult};
use crate::types::RedactedSecret;
use aho_corasick::{AhoCorasick, MatchKind};
use std::sync::atomic::Ordering;

use super::Redactor;

#[derive(Default)]
pub(super) struct Dictionary {
    pub(super) entries: Vec<(RedactedSecret, String)>,
    pub(super) matcher: Option<AhoCorasick>,
    max_multiline_bytes: usize,
}

impl Dictionary {
    fn with_new_secrets(&self, items: &[(&str, &str)]) -> Vec<(RedactedSecret, String)> {
        let mut candidate_entries: Vec<(RedactedSecret, String)> = self
            .entries
            .iter()
            .map(|(entry, label)| (RedactedSecret::new(entry.expose_secret()), label.clone()))
            .collect();
        for &(kind, secret) in items {
            if secret.is_empty() {
                continue;
            }
            if candidate_entries
                .iter()
                .any(|(entry, _)| entry.expose_secret() == secret)
            {
                continue;
            }
            let safe_kind = sanitize_kind(kind);
            candidate_entries.push((
                RedactedSecret::new(secret),
                format!("<REDACTED:{safe_kind}>"),
            ));
        }

        candidate_entries
    }

    /// Only commit starts for which even the longest registered match can be decided.
    /// A match may consume bytes beyond that boundary.
    pub(super) fn replace_prefix(&self, input: &[u8], eof: bool, out: &mut Vec<u8>) -> usize {
        let Some(matcher) = &self.matcher else {
            out.extend_from_slice(input);
            return input.len();
        };
        let boundary = if eof {
            input.len()
        } else {
            let safe_prefix = input.len().saturating_sub(matcher.max_pattern_len() - 1);
            // Entire lines can be released promptly when only single-line secrets remain
            // undecided. A multiline pattern still gets its full lookahead across newlines.
            let cross_line_limit = input
                .len()
                .saturating_sub(self.max_multiline_bytes.saturating_sub(1));
            input[safe_prefix..cross_line_limit]
                .iter()
                .rposition(|&b| b == b'\n')
                .map_or(safe_prefix, |nl| safe_prefix + nl + 1)
        };
        if boundary == 0 {
            return 0;
        }

        let mut consumed = 0;
        for found in matcher
            .find_iter(input)
            .take_while(|m| m.start() < boundary)
        {
            out.extend_from_slice(&input[consumed..found.start()]);
            out.extend_from_slice(self.entries[found.pattern().as_usize()].1.as_bytes());
            consumed = found.end();
        }
        if consumed < boundary {
            out.extend_from_slice(&input[consumed..boundary]);
            consumed = boundary;
        }
        consumed
    }
}

fn sanitize_kind(kind: &str) -> &str {
    if !kind.is_empty()
        && kind.len() <= 48
        && kind.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        kind
    } else {
        "secret"
    }
}

impl Redactor {
    /// 在秘密值可能接触任何出口前将其注册进实时词典（空串忽略）。
    pub fn register(&self, kind: &str, secret: &str) {
        self.register_batch(&[(kind, secret)]);
    }

    /// 可失败单条秘密登记：自动机构建失败时返回错误，绝不发布半成品词典状态。
    pub fn try_register(&self, kind: &str, secret: &str) -> DmcResult<()> {
        self.try_register_batch(&[(kind, secret)])
    }

    /// 批量登记 `(kind, secret)`：在局部候选词典完成排序与自动机构建后再原子发布。
    pub fn register_batch(&self, items: &[(&str, &str)]) {
        if let Err(err) = self.try_register_batch(items) {
            panic!("redactor dictionary registration failed: {}", err.code);
        }
    }

    /// 可失败批量登记 `(kind, secret)`：先在读锁下快检是否全部已存在（全命中零写锁开销），
    /// 有新秘密时在局部候选副本上完成去重、排序与 `AhoCorasick` 构建，成功后再一次性交换完整状态并递增修订号。
    pub fn try_register_batch(&self, items: &[(&str, &str)]) -> DmcResult<()> {
        self.try_register_batch_with(items, build_dictionary_matcher)
    }

    pub(super) fn try_register_batch_with<F>(
        &self,
        items: &[(&str, &str)],
        build_matcher: F,
    ) -> DmcResult<()>
    where
        F: FnOnce(&[(RedactedSecret, String)]) -> Result<AhoCorasick, String>,
    {
        if items.iter().all(|(_, secret)| secret.is_empty()) {
            return Ok(());
        }
        {
            let dict = self.dictionary.read().unwrap_or_else(|e| e.into_inner());
            let all_known = dict.matcher.is_some()
                && items
                    .iter()
                    .filter(|(_, secret)| !secret.is_empty())
                    .all(|(_, secret)| {
                        dict.entries
                            .iter()
                            .any(|(entry, _)| entry.expose_secret() == *secret)
                    });
            if all_known {
                return Ok(());
            }
        }

        let mut dict = self.dictionary.write().unwrap_or_else(|e| e.into_inner());
        let mut candidate_entries = dict.with_new_secrets(items);
        if candidate_entries.len() == dict.entries.len() && dict.matcher.is_some() {
            return Ok(());
        }

        candidate_entries.sort_by_key(|(entry, _)| std::cmp::Reverse(entry.expose_secret().len()));
        let candidate_matcher = build_matcher(&candidate_entries).map_err(|reason| {
            DmcError::internal(format!("Failed to build redaction automaton: {reason}"))
        })?;

        let max_multiline_bytes = candidate_entries
            .iter()
            .map(|(s, _)| s.expose_secret())
            .filter(|s| s.contains('\n'))
            .map(str::len)
            .max()
            .unwrap_or(0);
        *dict = Dictionary {
            max_multiline_bytes,
            entries: candidate_entries,
            matcher: Some(candidate_matcher),
        };
        self.revision.fetch_add(1, Ordering::Release);
        Ok(())
    }

    /// 返回共享词典修订号，每次成功发布一批新增秘密时递增一次。
    ///
    /// 先获取词典共享读锁，确保正在进行中的并发秘密登记完成自动机重建并递增修订号后才返回。
    pub fn revision(&self) -> u64 {
        let _dict = self.dictionary.read().unwrap_or_else(|e| e.into_inner());
        self.revision.load(Ordering::Acquire)
    }
}

fn build_dictionary_matcher(entries: &[(RedactedSecret, String)]) -> Result<AhoCorasick, String> {
    AhoCorasick::builder()
        .match_kind(MatchKind::LeftmostLongest)
        .build(entries.iter().map(|(entry, _)| entry.expose_secret()))
        .map_err(|err| err.to_string())
}
