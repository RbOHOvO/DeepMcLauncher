//! Incrementally frame bounded SSE lines, preserving UTF-8 across chunks and folding CRLF.

use dmc_core::{DmcError, DmcResult};
use std::borrow::Cow;

#[derive(Default)]
pub(crate) struct SseLines {
    partial: Vec<u8>,
    after_cr: bool,
    started: bool,
}

impl SseLines {
    pub fn next<'a>(
        &mut self,
        bytes: &mut &'a [u8],
        limit: usize,
    ) -> DmcResult<Option<Cow<'a, [u8]>>> {
        if self.after_cr && !bytes.is_empty() {
            self.after_cr = false;
            if bytes.starts_with(b"\n") {
                *bytes = &bytes[1..];
            }
        }
        let end = bytes.iter().position(|b| matches!(b, b'\n' | b'\r'));
        let len = end.unwrap_or(bytes.len());
        if self.partial.len().saturating_add(len) > limit {
            return Err(DmcError::network("SSE 单行超过体积上限。"));
        }
        let piece = &bytes[..len];
        if end.is_none() {
            self.partial.extend_from_slice(piece);
            *bytes = &[];
            return Ok(None);
        }
        self.after_cr = bytes[len] == b'\r';
        *bytes = &bytes[len + 1..];
        let mut line = if self.partial.is_empty() {
            Cow::Borrowed(piece)
        } else {
            self.partial.extend_from_slice(piece);
            Cow::Owned(std::mem::take(&mut self.partial))
        };
        if !self.started {
            self.started = true;
            if line.starts_with(b"\xef\xbb\xbf") {
                line = match line {
                    Cow::Borrowed(line) => Cow::Borrowed(&line[3..]),
                    Cow::Owned(mut line) => {
                        line.drain(..3);
                        Cow::Owned(line)
                    }
                };
            }
        }
        Ok(Some(line))
    }

    pub fn tail(self) -> Vec<u8> {
        let mut line = self.partial;
        if !self.started && line.starts_with(b"\xef\xbb\xbf") {
            line.drain(..3);
        }
        line
    }

    pub fn blank_follows(&self, bytes: &[u8]) -> bool {
        let rest = if self.after_cr {
            bytes.strip_prefix(b"\n").unwrap_or(bytes)
        } else {
            bytes
        };
        rest.starts_with(b"\n") || rest.starts_with(b"\r")
    }
}
