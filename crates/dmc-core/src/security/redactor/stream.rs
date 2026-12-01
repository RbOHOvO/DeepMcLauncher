//! Bounded line-by-line redaction, including registered secrets spanning chunk boundaries.

use super::Redactor;
use crate::error::DmcResult;
use std::io::{ErrorKind, Read, Write};

/// 流式脱敏单行缓冲上限（64 KiB）；超过此长度仍未遇换行的超长行将整行替换为 `<REDACTED:oversized_line>`。
pub const MAX_STREAM_LINE_BYTES: usize = 64 * 1024;
const OVERSIZED_LINE_PLACEHOLDER: &[u8] = b"<REDACTED:oversized_line>";

impl Redactor {
    /// `redact_stream` 的语义别名：对任意字节读取流执行带 64 KiB 单行安全预算的流式脱敏。
    pub fn redact_reader(&self, reader: impl Read, writer: impl Write) -> DmcResult<()> {
        self.redact_stream(reader, writer)
    }

    /// 跨分块边界流式替换已登记秘密，并对 `MAX_STREAM_LINE_BYTES`（64 KiB）以内的完整行执行结构化脱敏；
    /// 若单行超过 64 KiB 仍未换行，则整行替换为 `<REDACTED:oversized_line>` 并排空至行尾，兼顾恒定内存与零半截秘密泄露。
    pub fn redact_stream(&self, mut reader: impl Read, mut writer: impl Write) -> DmcResult<()> {
        let mut chunk = [0_u8; 8192];
        let mut pending = Vec::new();
        let mut registered = Vec::new();
        let mut line = StreamLine::default();
        loop {
            let count = match reader.read(&mut chunk) {
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                result => result?,
            };
            pending.extend_from_slice(&chunk[..count]);
            registered.clear();
            let consumed = self.replace_registered_prefix(&pending, count == 0, &mut registered);
            pending.drain(..consumed);

            for piece in registered.split_inclusive(|&b| b == b'\n') {
                line.push(piece, self, &mut writer)?;
            }
            if count == 0 {
                return line.finish(self, &mut writer);
            }
        }
    }
}

#[derive(Default)]
struct StreamLine {
    bytes: Vec<u8>,
    // Remember the last discarded byte so a CRLF split between reads stays a CRLF.
    discarded_tail: Option<u8>,
}

impl StreamLine {
    fn push(
        &mut self,
        piece: &[u8],
        redactor: &Redactor,
        writer: &mut impl Write,
    ) -> DmcResult<()> {
        if self.discarded_tail.is_some() || self.bytes.len() + piece.len() > MAX_STREAM_LINE_BYTES {
            if piece.ends_with(b"\n") {
                let previous = self.discarded_tail.or_else(|| self.bytes.last().copied());
                let crlf = piece.ends_with(b"\r\n") || (piece == b"\n" && previous == Some(b'\r'));
                write_oversized_marker(writer, Some(crlf))?;
                self.discarded_tail = None;
            } else {
                self.discarded_tail = piece.last().copied();
            }
            self.bytes.clear();
        } else {
            self.bytes.extend_from_slice(piece);
            if piece.ends_with(b"\n") {
                self.write_line(redactor, writer)?;
                self.bytes.clear();
            }
        }
        Ok(())
    }

    fn write_line(&self, redactor: &Redactor, writer: &mut impl Write) -> DmcResult<()> {
        writer.write_all(
            redactor
                .redact_structured(String::from_utf8_lossy(&self.bytes))
                .as_bytes(),
        )?;
        Ok(())
    }

    fn finish(&self, redactor: &Redactor, writer: &mut impl Write) -> DmcResult<()> {
        if self.discarded_tail.is_some() {
            write_oversized_marker(writer, None)
        } else if !self.bytes.is_empty() {
            self.write_line(redactor, writer)
        } else {
            Ok(())
        }
    }
}

fn write_oversized_marker(writer: &mut impl Write, crlf: Option<bool>) -> DmcResult<()> {
    writer.write_all(OVERSIZED_LINE_PLACEHOLDER)?;
    match crlf {
        Some(true) => writer.write_all(b"\r\n")?,
        Some(false) => writer.write_all(b"\n")?,
        None => {}
    }
    Ok(())
}
