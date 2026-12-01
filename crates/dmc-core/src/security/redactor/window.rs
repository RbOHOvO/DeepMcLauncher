//! `Redactor` 头尾截断窗口与前缀字节流的跨行词典脱敏辅助（单次读锁内完成边界裁切与匹配）。

use aho_corasick::AhoCorasick;

use super::Redactor;

/// 头尾截断日志窗口的单次读锁原子词典清洗输入参数。
pub(crate) struct WindowSliceSpec<'a> {
    pub full: &'a [u8],
    pub win_start: usize,
    pub win_end: usize,
    pub clipped_before: bool,
    pub clipped_after: bool,
    pub skip_partial_start: bool,
    pub keep_last_if_unclipped: bool,
}

impl WindowSliceSpec<'_> {
    fn decidable_range(&self, undecided: usize) -> Option<std::ops::Range<usize>> {
        let decidable_start = if self.clipped_before {
            undecided.min(self.full.len())
        } else {
            0
        };
        let decidable_end = if self.clipped_after {
            self.full.len().saturating_sub(undecided)
        } else {
            self.full.len()
        };
        if decidable_start >= decidable_end {
            return None;
        }

        let mut eff_start = self.win_start.max(decidable_start);
        let eff_end = self.win_end.min(decidable_end);
        if eff_start >= eff_end {
            return None;
        }

        let need_skip = self.skip_partial_start
            || (eff_start > self.win_start && self.full[eff_start - 1] != b'\n');
        if need_skip {
            let nl = self.full[eff_start..eff_end]
                .iter()
                .position(|&b| b == b'\n')?;
            eff_start += nl + 1;
        }
        if eff_start >= eff_end {
            return None;
        }

        Some(eff_start..eff_end)
    }
}

impl Redactor {
    /// 返回当前已登记秘密中的最长字节长度（空词典为 `0`），供头尾日志窗口估算上下文预读预算。
    pub(crate) fn max_registered_pattern_len(&self) -> usize {
        self.dictionary
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .matcher
            .as_ref()
            .map_or(0, AhoCorasick::max_pattern_len)
    }

    /// 流式消费前缀字节并替换跨行/跨块已登记秘密，返回本次 `input` 中已决定的字节数。
    pub(crate) fn replace_registered_prefix(
        &self,
        input: &[u8],
        eof: bool,
        out: &mut Vec<u8>,
    ) -> usize {
        self.dictionary
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .replace_prefix(input, eof, out)
    }

    /// 在**单次 `dictionary.read()` 读锁**内原子计算 `undecided` 边界省略、换行对齐与跨行词典匹配：
    /// 即便文件预读与本次调用之间并发注册了更长的多行秘密，`undecided` 也会在同一把读锁内自动收紧
    /// 可判定区间 `[eff_start..eff_end]`，彻底消除分离读锁导致的截断边界半截秘密明文泄漏窗口（`P1-F`）。
    pub(crate) fn redact_window_atomic(
        &self,
        spec: WindowSliceSpec<'_>,
    ) -> Option<(Vec<u8>, bool)> {
        let dict = self.dictionary.read().unwrap_or_else(|e| e.into_inner());
        let undecided = dict
            .matcher
            .as_ref()
            .map_or(0, AhoCorasick::max_pattern_len)
            .saturating_sub(1);

        let range = spec.decidable_range(undecided)?;
        let (eff_start, eff_end) = (range.start, range.end);
        let keep_last = spec.keep_last_if_unclipped && eff_end == spec.win_end;
        let Some(matcher) = &dict.matcher else {
            return Some((spec.full[eff_start..eff_end].to_vec(), keep_last));
        };

        let mut out = Vec::with_capacity(eff_end - eff_start);
        let mut cursor = eff_start;
        for found in matcher.find_iter(spec.full) {
            if found.end() <= eff_start {
                continue;
            }
            if found.start() >= eff_end {
                break;
            }
            if found.start() > cursor {
                out.extend_from_slice(&spec.full[cursor..found.start()]);
            }
            out.extend_from_slice(dict.entries[found.pattern().as_usize()].1.as_bytes());
            if found.end() >= eff_end {
                cursor = eff_end;
                break;
            }
            cursor = found.end();
        }
        if cursor < eff_end {
            out.extend_from_slice(&spec.full[cursor..eff_end]);
        }
        Some((out, keep_last))
    }
}
