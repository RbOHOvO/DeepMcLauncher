//! 读取有界崩溃日志窗口，验证文本编码并对完整行脱敏。

use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};

use crate::security::{RedactionExit, Redactor, MAX_STREAM_LINE_BYTES};

const OMITTED: &[u8] = b"<REDACTED:binary_or_unrecognized_encoding_omitted>\n";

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

    fn skip_partial_line(self, reader: &mut impl Read) -> io::Result<()> {
        while let Some(unit) = self.read_unit(reader)? {
            if unit < 128 && !ascii_text_byte(unit as u8) {
                return Err(binary());
            }
            if unit == u16::from(b'\n') {
                break;
            }
        }
        Ok(())
    }

    fn decode(self, mut reader: impl Read, clipped_end: bool) -> io::Result<Vec<u8>> {
        let mut bytes = Vec::new();
        if matches!(self, Self::Utf8) {
            reader.read_to_end(&mut bytes)?;
        } else {
            while let Some(first) = self.read_unit(&mut reader)? {
                let codepoint = if (0xd800..=0xdbff).contains(&first) {
                    let Some(second) = self.read_unit(&mut reader)? else {
                        if clipped_end {
                            break;
                        }
                        return Err(binary());
                    };
                    if !(0xdc00..=0xdfff).contains(&second) {
                        return Err(binary());
                    }
                    0x10000 + (u32::from(first - 0xd800) << 10) + u32::from(second - 0xdc00)
                } else {
                    u32::from(first)
                };
                let character = char::from_u32(codepoint).ok_or_else(binary)?;
                bytes.extend_from_slice(character.encode_utf8(&mut [0; 4]).as_bytes());
            }
        }
        // 全部有界窗口校验后才写入 ZIP，以免二进制内容之前的行被部分导出。
        if !safe_text_bytes(&bytes)
            || std::str::from_utf8(&bytes)
                .err()
                .is_some_and(|error| !clipped_end || error.error_len().is_some())
        {
            return Err(binary());
        }
        Ok(bytes)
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

fn decoded_window(file: File, limit: u64, tail: bool) -> io::Result<(Vec<u8>, bool)> {
    let size = file.metadata()?.len();
    let mut reader = BufReader::new(file);
    let (encoding, bom) = Encoding::detect(reader.fill_buf()?)?;
    let width = encoding.width();
    let clipped_end = !tail && size > limit;
    let end = if clipped_end {
        limit / width * width
    } else {
        size
    };
    let start = if tail {
        size.saturating_sub(limit).div_ceil(width) * width
    } else {
        bom
    };
    let start = start.max(bom).min(end);
    let skip_partial = if start > bom {
        reader.seek(SeekFrom::Start(start - width))?;
        encoding.read_unit(&mut reader)? != Some(u16::from(b'\n'))
    } else {
        reader.seek(SeekFrom::Start(start))?;
        false
    };
    let mut window = reader.take(end - start);
    if skip_partial {
        encoding.skip_partial_line(&mut window)?;
    }
    Ok((encoding.decode(window, clipped_end)?, !clipped_end))
}

/// 按日志来源读取文件头或尾，解码验证后逐行脱敏。
pub(crate) fn write_redacted_lines(
    file: File,
    writer: &mut impl Write,
    limit: u64,
    tail: bool,
    redactor: &Redactor,
    exit: RedactionExit,
) -> io::Result<()> {
    match decoded_window(file, limit, tail) {
        Ok((bytes, keep_last)) => redact_lines(bytes.as_slice(), writer, keep_last, redactor, exit),
        Err(error) if error.kind() == io::ErrorKind::InvalidData => writer.write_all(OMITTED),
        Err(error) => Err(error),
    }
}

/// 脱敏并写出完整行，替换超长行并丢弃文件截断处的残行。
pub(super) fn redact_lines(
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
            let complete = bytes.ends_with(b"\n") || reader.skip_until(b'\n')? != 0;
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
