//! 读取有界崩溃日志窗口，验证文本编码，先做跨行词典匹配再对完整行做结构化脱敏。

use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};

use crate::security::{RedactionExit, Redactor, MAX_STREAM_LINE_BYTES};

const OMITTED: &[u8] = b"<REDACTED:binary_or_unrecognized_encoding_omitted>\n";
/// 头尾截取窗口的额外匹配上下文上限（256 KiB）；超出此长度仍无法判定的超长秘密边界片段直接省略。
const WINDOW_CONTEXT_CAP_BYTES: u64 = 256 * 1024;

#[derive(Clone, Copy)]
enum Encoding {
    Utf8,
    Utf16 { little_endian: bool },
}

impl Encoding {
    fn detect(sample: &[u8]) -> io::Result<(Self, u64)> {
        if sample.starts_with(b"\xff\xfe\0\0") || sample.starts_with(b"\0\0\xfe\xff") {
            return Err(binary());
        }
        if sample.starts_with(b"\xef\xbb\xbf") {
            return Ok((Self::Utf8, 3));
        }
        for (little_endian, bom) in [(true, b"\xff\xfe"), (false, b"\xfe\xff")] {
            if sample.starts_with(bom) {
                return Ok((Self::Utf16 { little_endian }, 2));
            }
        }
        for little_endian in [true, false] {
            let utf16 = Self::Utf16 { little_endian };
            let ascii_index = usize::from(!little_endian);
            let pairs = sample.as_chunks::<2>().0.iter().take(256);
            let count = pairs.len();
            let matches = pairs
                .filter(|pair| pair[1 - ascii_index] == 0 && ascii_text_byte(pair[ascii_index]))
                .count();
            if count >= 4 && matches * 5 >= count * 4 {
                return Ok((utf16, 0));
            }
        }
        if safe_text_bytes(sample)
            && std::str::from_utf8(sample)
                .err()
                .is_none_or(|error| error.error_len().is_none())
        {
            Ok((Self::Utf8, 0))
        } else {
            Err(binary())
        }
    }

    fn width(self) -> u64 {
        match self {
            Self::Utf8 => 1,
            Self::Utf16 { .. } => 2,
        }
    }

    fn read_unit(self, reader: &mut impl Read) -> io::Result<Option<u16>> {
        let mut bytes = [0; 2];
        if reader.read(&mut bytes[..1])? == 0 {
            return Ok(None);
        }
        let value = match self {
            Self::Utf8 => u16::from(bytes[0]),
            Self::Utf16 { little_endian } => {
                if let Err(error) = reader.read_exact(&mut bytes[1..]) {
                    return Err(if error.kind() == io::ErrorKind::UnexpectedEof {
                        binary()
                    } else {
                        error
                    });
                }
                if little_endian {
                    u16::from_le_bytes(bytes)
                } else {
                    u16::from_be_bytes(bytes)
                }
            }
        };
        Ok(Some(value))
    }

    fn decode_spanned(
        self,
        mut reader: impl Read,
        rel_win_start: u64,
        rel_win_end: u64,
        clipped_before: bool,
        clipped_after: bool,
    ) -> io::Result<(Vec<u8>, usize, usize)> {
        if matches!(self, Self::Utf8) {
            let mut bytes = Vec::new();
            reader.read_to_end(&mut bytes)?;
            let lead_cont = if clipped_before {
                bytes
                    .iter()
                    .take(3)
                    .take_while(|&&b| (b & 0b1100_0000) == 0b1000_0000)
                    .count()
            } else {
                0
            };
            if lead_cont > 0 {
                bytes.drain(..lead_cont);
            }
            if !safe_text_bytes(&bytes) {
                return Err(binary());
            }
            if let Err(error) = std::str::from_utf8(&bytes) {
                if clipped_after && error.error_len().is_none() {
                    bytes.truncate(error.valid_up_to());
                } else {
                    return Err(binary());
                }
            }
            let text = std::str::from_utf8(&bytes).map_err(|_| binary())?;
            let mut ws = usize::try_from(rel_win_start.saturating_sub(lead_cont as u64))
                .unwrap_or(text.len())
                .min(text.len());
            while ws < text.len() && !text.is_char_boundary(ws) {
                ws += 1;
            }
            let mut we = usize::try_from(rel_win_end.saturating_sub(lead_cont as u64))
                .unwrap_or(text.len())
                .min(text.len());
            while we > ws && !text.is_char_boundary(we) {
                we -= 1;
            }
            return Ok((bytes, ws, we.max(ws)));
        }

        let mut bytes = Vec::new();
        let mut raw_pos = 0_u64;
        let mut win_start = None;
        let mut win_end = 0_usize;
        let mut first_unit = true;
        while let Some(first) = self.read_unit(&mut reader)? {
            let char_raw_start = raw_pos;
            raw_pos += 2;
            if first_unit {
                first_unit = false;
                if clipped_before && (0xdc00..=0xdfff).contains(&first) {
                    continue;
                }
            }
            let codepoint = if (0xd800..=0xdbff).contains(&first) {
                let Some(second) = self.read_unit(&mut reader)? else {
                    if clipped_after {
                        break;
                    }
                    return Err(binary());
                };
                raw_pos += 2;
                if !(0xdc00..=0xdfff).contains(&second) {
                    return Err(binary());
                }
                0x10000 + (u32::from(first - 0xd800) << 10) + u32::from(second - 0xdc00)
            } else {
                u32::from(first)
            };
            if win_start.is_none() && char_raw_start >= rel_win_start {
                win_start = Some(bytes.len());
            }
            let character = char::from_u32(codepoint).ok_or_else(binary)?;
            bytes.extend_from_slice(character.encode_utf8(&mut [0; 4]).as_bytes());
            if raw_pos <= rel_win_end {
                win_end = bytes.len();
            }
        }
        if !safe_text_bytes(&bytes) {
            return Err(binary());
        }
        let ws = win_start.unwrap_or(bytes.len());
        Ok((bytes, ws, win_end.max(ws)))
    }
}

fn ascii_text_byte(byte: u8) -> bool {
    matches!(byte, b'\t' | b'\n' | b'\r' | 0x1b | b' '..=b'~')
}

fn safe_text_bytes(bytes: &[u8]) -> bool {
    bytes
        .iter()
        .copied()
        .all(|byte| byte >= 128 || ascii_text_byte(byte))
}

fn binary() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "binary or unrecognized log encoding",
    )
}

struct DecodedWindow {
    full: Vec<u8>,
    win_start: usize,
    win_end: usize,
    clipped_before: bool,
    clipped_after: bool,
    skip_partial_start: bool,
    keep_last: bool,
}

fn decoded_window(
    file: File,
    limit: u64,
    tail: bool,
    max_pat_bytes: usize,
) -> io::Result<DecodedWindow> {
    let size = file.metadata()?.len();
    let mut reader = BufReader::new(file);
    let (encoding, bom) = Encoding::detect(reader.fill_buf()?)?;
    let width = encoding.width();
    let max_aligned_size = size / width * width;
    if width == 2 && size % 2 != 0 {
        return Err(binary());
    }
    let clipped_target_end = !tail && size > limit;
    let end = if clipped_target_end {
        (limit / width * width).max(bom).min(max_aligned_size)
    } else {
        max_aligned_size
    };
    let start = if tail {
        size.saturating_sub(limit).div_ceil(width) * width
    } else {
        bom
    }
    .max(bom)
    .min(end);

    let skip_partial_start = if start > bom {
        reader.seek(SeekFrom::Start(start - width))?;
        encoding.read_unit(&mut reader)? != Some(u16::from(b'\n'))
    } else {
        false
    };

    let ctx_raw = ((max_pat_bytes as u64).saturating_mul(width))
        .min(WINDOW_CONTEXT_CAP_BYTES)
        .div_ceil(width)
        * width;
    let raw_ctx_start = if start > bom && ctx_raw > 0 {
        start.saturating_sub(ctx_raw).max(bom)
    } else {
        start
    };
    let raw_ctx_end = if end < max_aligned_size && ctx_raw > 0 {
        end.saturating_add(ctx_raw).min(max_aligned_size)
    } else {
        end
    };

    let clipped_before = raw_ctx_start > bom;
    let clipped_after = raw_ctx_end < max_aligned_size;
    reader.seek(SeekFrom::Start(raw_ctx_start))?;
    let (full, win_start, win_end) = encoding.decode_spanned(
        (&mut reader).take(raw_ctx_end - raw_ctx_start),
        start - raw_ctx_start,
        end - raw_ctx_start,
        clipped_before,
        clipped_after,
    )?;

    Ok(DecodedWindow {
        full,
        win_start,
        win_end,
        clipped_before,
        clipped_after,
        skip_partial_start,
        keep_last: !clipped_target_end,
    })
}

/// 按日志来源读取文件头或尾：解码后先在含上下文的连续文本上运行跨行词典，省略无法判定的边界片段，再逐行结构化脱敏。
pub(crate) fn write_redacted_lines(
    file: File,
    writer: &mut impl Write,
    limit: u64,
    tail: bool,
    redactor: &Redactor,
    exit: RedactionExit,
) -> io::Result<()> {
    let max_pat = redactor.max_registered_pattern_len();
    let win = match decoded_window(file, limit, tail, max_pat) {
        Ok(win) => win,
        Err(error) if error.kind() == io::ErrorKind::InvalidData => {
            return writer.write_all(OMITTED)
        }
        Err(error) => return Err(error),
    };
    let Some((dict_scrubbed, keep_last)) =
        redactor.redact_window_atomic(crate::security::redactor::WindowSliceSpec {
            full: &win.full,
            win_start: win.win_start,
            win_end: win.win_end,
            clipped_before: win.clipped_before,
            clipped_after: win.clipped_after,
            skip_partial_start: win.skip_partial_start,
            keep_last_if_unclipped: win.keep_last,
        })
    else {
        return Ok(());
    };
    redact_post_dictionary_lines(dict_scrubbed.as_slice(), writer, keep_last, redactor, exit)
}

/// 先跨行流式替换已登记词典秘密，再逐行做结构化脱敏（替换超 64 KiB 超长行并丢弃截断残行）。
pub(super) fn redact_lines(
    mut reader: impl BufRead,
    writer: &mut impl Write,
    keep_last: bool,
    redactor: &Redactor,
    exit: RedactionExit,
) -> io::Result<()> {
    let mut raw = Vec::new();
    reader.read_to_end(&mut raw)?;
    let mut dict_scrubbed = Vec::with_capacity(raw.len());
    let _ = redactor.replace_registered_prefix(&raw, true, &mut dict_scrubbed);
    redact_post_dictionary_lines(dict_scrubbed.as_slice(), writer, keep_last, redactor, exit)
}

fn consume_through_newline(reader: &mut impl BufRead) -> io::Result<bool> {
    loop {
        let buf = reader.fill_buf()?;
        if buf.is_empty() {
            return Ok(false);
        }
        if let Some(pos) = buf.iter().position(|&b| b == b'\n') {
            reader.consume(pos + 1);
            return Ok(true);
        }
        let len = buf.len();
        reader.consume(len);
    }
}

fn redact_post_dictionary_lines(
    mut reader: impl BufRead,
    writer: &mut impl Write,
    keep_last: bool,
    redactor: &Redactor,
    exit: RedactionExit,
) -> io::Result<()> {
    let mut bytes = Vec::new();
    loop {
        bytes.clear();
        if reader
            .by_ref()
            .take(MAX_STREAM_LINE_BYTES as u64 + 1)
            .read_until(b'\n', &mut bytes)?
            == 0
        {
            return Ok(());
        }
        let complete = if bytes.len() > MAX_STREAM_LINE_BYTES {
            let complete = bytes.ends_with(b"\n") || consume_through_newline(&mut reader)?;
            bytes.clear();
            bytes.extend_from_slice(b"<REDACTED:oversized_line>\n");
            complete
        } else {
            bytes.ends_with(b"\n")
        };
        if complete || keep_last {
            writer.write_all(
                redactor
                    .redact_for_exit_cow(exit, &String::from_utf8_lossy(&bytes))
                    .as_bytes(),
            )?;
        }
    }
}
