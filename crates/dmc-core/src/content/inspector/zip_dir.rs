//! ZIP 中央目录边界预检与受限顺序读取器，拦截畸形尾记录与预算超限归档。

use std::io::SeekFrom::{Current, End, Start};
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use super::{limit_error, malformed_zip, Remaining};
use crate::error::DmcResult;

const END_SIZE: usize = 22;

pub(super) struct Directory {
    pub(super) start: u64,
    pub(super) end: u64,
    pub(super) archive_offset: u64,
    central: Vec<u8>,
    footer: Vec<u8>,
}

pub(super) fn read_directory(
    reader: &mut (impl Read + Seek),
    remaining: &mut Remaining,
) -> DmcResult<Directory> {
    let len = reader.seek(End(0))?;
    if len == 0 {
        return Err(crate::DmcError::invalid_params("JAR_ZERO_BYTE：文件为空"));
    }
    let tail_len = len.min((END_SIZE + u16::MAX as usize) as u64);
    let tail_start = reader.seek(Start(len - tail_len))?;
    let mut tail = vec![0; tail_len as usize];
    reader.read_exact(&mut tail)?;
    let end = tail.len().checked_sub(END_SIZE).ok_or_else(malformed_zip)?;
    let valid = |&at: &usize| {
        tail[at..].starts_with(b"PK\x05\x06\0\0\0\0")
            && field::<2>(&tail, at + 20)
                .is_ok_and(|len| usize::from(u16::from_le_bytes(len)) == end - at)
    };
    let index = (0..=end).rev().find(valid).ok_or_else(malformed_zip)?;
    let mut end = tail_start + index as u64;
    let mut footer = field::<END_SIZE>(&tail, index)?;
    let mut entries = u64::from(u16::from_le_bytes(field(&footer, 10)?));
    let mut size = u64::from(u32::from_le_bytes(field(&footer, 12)?));
    let mut offset = u64::from(u32::from_le_bytes(field(&footer, 16)?));
    let mut trailer = Vec::new();
    if entries == u16::MAX as u64 || offset == u32::MAX as u64 {
        let position = end.checked_sub(20).ok_or_else(malformed_zip)?;
        let locator = read_at::<20>(reader, position)?;
        if !locator.starts_with(b"PK\x06\x07") || u32::from_le_bytes(field(&locator, 16)?) != 1 {
            return Err(malformed_zip());
        }
        let record_offset = u64::from_le_bytes(field(&locator, 8)?);
        let mut record = read_at::<56>(reader, record_offset)?;
        let record_size = u64::from_le_bytes(field(&record, 4)?);
        let actual_size = position
            .checked_sub(record_offset)
            .and_then(|size| size.checked_sub(12));
        if record_size < 44
            || !record.starts_with(b"PK\x06\x06")
            || actual_size != Some(record_size)
            || record[16..24] != [0; 8]
            || u64::from_le_bytes(field(&record, 24)?) != u64::from_le_bytes(field(&record, 32)?)
        {
            return Err(malformed_zip());
        }

        entries = u64::from_le_bytes(field(&record, 32)?);
        size = u64::from_le_bytes(field(&record, 40)?);
        offset = u64::from_le_bytes(field(&record, 48)?);
        // 固定长度的尾记录快照隔离了预检后对 ZIP64 条目数或扩展区的改写。
        record[4..12].copy_from_slice(&44_u64.to_le_bytes());
        trailer.extend(record);
        trailer.extend(locator);
        end = record_offset;
    } else if u16::from_le_bytes(field(&footer, 8)?) != entries as u16 {
        return Err(malformed_zip());
    }

    let start = end.checked_sub(size).ok_or_else(malformed_zip)?;
    let archive_offset = start.checked_sub(offset).ok_or_else(malformed_zip)?;
    if entries > remaining.entries as u64 {
        return Err(limit_error("树内累计条目"));
    }
    if size > remaining.bytes {
        return Err(limit_error("树内累计字节"));
    }
    reader.seek(Start(start))?;
    let mut central = vec![0; size as usize];
    reader.read_exact(&mut central)?;
    validate_raw_names(&central, entries)?;
    remaining.bytes -= size;
    remaining.entries -= entries as usize;
    footer[20..].fill(0);
    trailer.extend(footer);
    Ok(Directory {
        start,
        end,
        archive_offset,
        central,
        footer: trailer,
    })
}

/// Inspect the bounded central records before zip indexes them by decoded filename.
fn validate_raw_names(central: &[u8], count: u64) -> DmcResult<()> {
    let mut names = std::collections::HashSet::new();
    let mut records = central;
    for _ in 0..count {
        if !records.starts_with(b"PK\x01\x02") {
            return Err(malformed_zip());
        }
        let name_end = 46 + usize::from(u16::from_le_bytes(field(records, 28)?));
        let extra_len = usize::from(u16::from_le_bytes(field(records, 30)?));
        let comment_len = usize::from(u16::from_le_bytes(field(records, 32)?));
        let name = records.get(46..name_end).ok_or_else(malformed_zip)?;
        if !names.insert(name) {
            return Err(crate::DmcError::invalid_params(
                "JAR_INVALID_ZIP：ZIP 中央目录包含重复条目",
            ));
        }
        records = records
            .get(name_end + extra_len + comment_len..)
            .ok_or_else(malformed_zip)?;
    }
    if !records.is_empty() {
        return Err(malformed_zip());
    }
    Ok(())
}

fn field<const N: usize>(bytes: &[u8], at: usize) -> DmcResult<[u8; N]> {
    bytes
        .get(at..at + N)
        .and_then(|slice| slice.try_into().ok())
        .ok_or_else(malformed_zip)
}

fn read_at<const N: usize>(reader: &mut (impl Read + Seek), at: u64) -> DmcResult<[u8; N]> {
    let mut bytes = [0; N];
    reader.seek(Start(at))?;
    reader.read_exact(&mut bytes).map_err(|err| {
        if err.kind() == io::ErrorKind::UnexpectedEof {
            malformed_zip()
        } else {
            err.into()
        }
    })?;
    Ok(bytes)
}

// 限制 zip 初始化时的读取位置，防止破损目录触发对未校验尾记录的回溯。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    FooterSearch,
    Footer,
    CentralProbe,
    Central,
}

pub(super) struct DirectoryReader<R> {
    inner: R,
    directory: Directory,
    progress: Arc<AtomicU64>,
    pos: u64,
    phase: Phase,
}

impl<R> DirectoryReader<R> {
    pub(super) fn new(inner: R, directory: Directory, progress: Arc<AtomicU64>) -> Self {
        Self {
            inner,
            directory,
            progress,
            pos: 0,
            phase: Phase::FooterSearch,
        }
    }
}

impl<R: Read + Seek> Read for DirectoryReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.progress.load(Ordering::Relaxed) == u64::MAX {
            return self.inner.read(buf);
        }
        let dir = &self.directory;
        let read =
            if self.pos >= dir.end && matches!(self.phase, Phase::FooterSearch | Phase::Footer) {
                let offset = (self.pos - dir.end) as usize;
                dir.footer.get(offset..).unwrap_or_default().read(buf)?
            } else {
                let n = (buf.len() as u64).min(dir.end.saturating_sub(self.pos)) as usize;
                if self.phase == Phase::FooterSearch {
                    buf[..n].fill(0);
                    n
                } else {
                    let offset = self
                        .pos
                        .checked_sub(dir.start)
                        .ok_or(io::ErrorKind::InvalidData)?;
                    dir.central
                        .get(offset as usize..)
                        .ok_or(io::ErrorKind::InvalidData)?
                        .read(&mut buf[..n])?
                }
            };
        self.pos += read as u64;
        Ok(read)
    }
}

impl<R: Seek> Seek for DirectoryReader<R> {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        if self.progress.load(Ordering::Relaxed) == u64::MAX {
            return self.inner.seek(from);
        }
        use Phase::*;
        let dir = &self.directory;
        let len = dir.end + dir.footer.len() as u64;
        let footer = len - END_SIZE as u64;
        let at = match from {
            End(0) => {
                self.pos = len;
                return Ok(len);
            }
            Current(0) => return Ok(self.pos),
            Start(at) => at,
            _ => return Err(io::ErrorKind::InvalidData.into()),
        };
        let zip64 = dir.footer.len() > END_SIZE;
        match self.phase {
            FooterSearch | Footer if at == footer => self.phase = Footer,
            FooterSearch => {}
            Footer if zip64 && (at == dir.end || at == footer - 20) => {}
            Footer | CentralProbe if at == dir.start => {
                self.inner.seek(from)?;
                self.phase = if self.phase == Footer && !zip64 {
                    CentralProbe
                } else {
                    Central
                };
                self.progress.store(at, Ordering::Relaxed);
            }
            Central if at == self.pos => self.progress.store(at, Ordering::Relaxed),
            _ => return Err(io::ErrorKind::InvalidData.into()),
        }
        self.pos = at;
        Ok(at)
    }
}
