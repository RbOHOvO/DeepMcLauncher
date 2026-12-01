//! 实例玩家工作区的有界文本读写、检索与父目录句柄约束。

#[path = "workspace_io.rs"]
mod workspace_io;

use std::borrow::Cow;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::dir_handle::{BoundChildKind, BoundDir, BoundTarget};
use super::snapshots_io::fingerprint;
use crate::error::{DmcError, DmcResult};
use crate::security::{sandbox::sandbox_relative, Redactor};
use crate::types::SandboxAccessMode::PlayerContent;

pub(super) use workspace_io::*;

/// 工作区文本默认字节上限（2 MiB）。
pub const WORKSPACE_MAX_TEXT_BYTES: u64 = 2 * 1024 * 1024;
const MAX_SCAN_ENTRIES: usize = 4096;
const MAX_SEARCH_HITS: usize = 500;

/// 一个玩家内容工作区。正式实例写入由调用方持有实例写锁并编排快照与修订号。
#[derive(Clone)]
pub struct WorkspaceStore {
    root: PathBuf,
    bound: Option<Arc<BoundDir>>,
    redactor: Option<Redactor>,
}

impl std::fmt::Debug for WorkspaceStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkspaceStore")
            .field("root", &self.root)
            .finish_non_exhaustive()
    }
}

/// 工作区写入前后的文件指纹。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WorkspaceWriteOutcome {
    /// 原文件的 SHA-256，新建时为空。
    pub before_sha256: Option<String>,
    /// 写入后的 SHA-256。
    pub after_sha256: String,
}

/// 一条工作区目录记录。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WorkspaceEntry {
    /// 工作区相对路径。
    pub rel_path: String,
    /// 是否为子目录。
    pub is_dir: bool,
}

/// 一条文本命中。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WorkspaceSearchHit {
    /// 工作区相对路径。
    pub rel_path: String,
    /// 从 1 开始的行号。
    pub line_number: usize,
    /// 命中行的内容。
    pub text: String,
}

impl WorkspaceStore {
    /// 为指定实例根目录构造工作区句柄。
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            bound: None,
            redactor: None,
        }
    }

    pub(crate) fn from_bound(bound: BoundDir) -> Self {
        Self {
            root: bound.path().to_owned(),
            bound: Some(Arc::new(bound)),
            redactor: None,
        }
    }

    pub(crate) fn with_redactor(mut self, redactor: &Redactor) -> Self {
        self.redactor = Some(redactor.clone());
        self
    }

    fn bind(&self) -> DmcResult<BoundDir> {
        match &self.bound {
            Some(bound) => bound.try_clone(),
            None => BoundDir::open_trusted_root(&self.root),
        }
    }

    fn target(&self, rel: &str, create: bool) -> DmcResult<BoundTarget> {
        self.bind()?
            .target(&sandbox_relative(Path::new(rel), PlayerContent)?, create)
    }

    fn redact<'a>(&self, text: &'a str) -> Cow<'a, str> {
        self.redactor
            .as_ref()
            .map_or(Cow::Borrowed(text), |r| r.redact_document_lines(text))
    }

    /// 列出允许目录下的直接子项。
    pub fn list_dir(&self, rel_path: &str) -> DmcResult<Vec<WorkspaceEntry>> {
        let path = sandbox_relative(Path::new(rel_path), PlayerContent)?;
        let dir = self
            .bind()?
            .open_subdir(&path)?
            .ok_or_else(|| DmcError::not_found("Missing workspace directory"))?;
        let mut entries = Vec::new();
        for name in dir.sorted_entry_names()? {
            let rel = format!("{rel_path}/{name}");
            if !valid_entry(&name, &rel) {
                continue;
            }
            let is_dir = match dir.open_child_entry(&name)? {
                BoundChildKind::Dir(_) => true,
                BoundChildKind::File(..) => false,
                _ => continue,
            };
            entries.push(WorkspaceEntry {
                rel_path: rel,
                is_dir,
            });
        }
        Ok(entries)
    }

    /// 读取 UTF-8 文本的指定行段，偏移量从 0 开始并保留换行。
    pub fn read_text(
        &self,
        rel_path: &str,
        offset_line: usize,
        limit_lines: usize,
        max_bytes: Option<u64>,
    ) -> DmcResult<String> {
        let file = self.target(rel_path, false)?;
        let limit = max_bytes
            .unwrap_or(WORKSPACE_MAX_TEXT_BYTES)
            .min(WORKSPACE_MAX_TEXT_BYTES);
        let raw = utf8(file.read_bounded(limit)?)?;
        let text = self.redact(&raw);
        Ok(text
            .split_inclusive('\n')
            .skip(offset_line)
            .take(limit_lines)
            .collect())
    }

    /// 原子创建或替换 UTF-8 文本，返回写入前后的指纹。
    pub fn write_text(&self, rel_path: &str, text: &str) -> DmcResult<WorkspaceWriteOutcome> {
        ensure_text_limit(text.len())?;
        let file = self.target(rel_path, true)?;
        let before_sha256 = file.sha()?;
        file.replace(|f| Ok(f.write_all(text.as_bytes())?))?;
        Ok(WorkspaceWriteOutcome {
            before_sha256,
            after_sha256: fingerprint(text.as_bytes()),
        })
    }

    /// 原子替换恰好出现一次的字面片段，原内容有歧义时拒绝写入。
    pub fn edit_text(
        &self,
        rel_path: &str,
        old: &str,
        new: &str,
    ) -> DmcResult<WorkspaceWriteOutcome> {
        let file = self.target(rel_path, false)?;
        let text = utf8(file.read_bounded(WORKSPACE_MAX_TEXT_BYTES)?)?;
        let updated = replace_unique_text(&text, old, new)?;
        ensure_text_limit(updated.len())?;
        file.replace(|f| Ok(f.write_all(updated.as_bytes())?))?;
        Ok(WorkspaceWriteOutcome {
            before_sha256: Some(fingerprint(text.as_bytes())),
            after_sha256: fingerprint(updated.as_bytes()),
        })
    }

    /// 删除允许路径下的普通文件。
    pub fn delete_entry(&self, rel_path: &str) -> DmcResult<()> {
        let file = self.target(rel_path, false)?;
        file.open()?
            .ok_or_else(|| DmcError::not_found("Workspace file does not exist"))?;
        file.unlink()
    }

    /// 在玩家目录递归搜索文本子串，扫描和返回数量均有硬上限。
    pub fn search_text(
        &self,
        rel_path: &str,
        query: &str,
        case_insensitive: bool,
        max_files: usize,
        max_hits: usize,
    ) -> DmcResult<Vec<WorkspaceSearchHit>> {
        let path = sandbox_relative(Path::new(rel_path), PlayerContent)?;
        let root = self.bind()?;
        let mut files = max_files.min(MAX_SCAN_ENTRIES);
        let max_hits = max_hits.min(MAX_SEARCH_HITS);
        let query = if case_insensitive {
            query.to_lowercase()
        } else {
            query.to_owned()
        };
        let mut hits = Vec::new();
        if query.is_empty() || max_hits == 0 || files == 0 {
            return Ok(hits);
        }
        let parent = root
            .open_subdir(path.parent().unwrap_or(Path::new("")))?
            .ok_or_else(|| DmcError::not_found("Missing workspace directory"))?;
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| DmcError::invalid_params("Missing workspace filename"))?;
        let dir = match parent.open_child_entry(name)? {
            BoundChildKind::File(file, len) => {
                self.search_file(
                    (file, len),
                    rel_path,
                    &query,
                    case_insensitive,
                    max_hits,
                    &mut hits,
                )?;
                return Ok(hits);
            }
            BoundChildKind::Dir(dir) => dir,
            BoundChildKind::Missing => return Err(DmcError::not_found("Missing workspace entry")),
            _ => {
                return Err(DmcError::sandbox_violation(
                    "Expected a regular workspace entry",
                ))
            }
        };
        let mut pending = vec![rel_path.to_owned()];
        let mut first = Some(dir);
        let mut budget = MAX_SCAN_ENTRIES;
        while let Some(parent) = pending.pop() {
            if files == 0 || budget == 0 || hits.len() == max_hits {
                break;
            }
            let dir = match first.take() {
                Some(dir) => dir,
                None => {
                    let path = sandbox_relative(Path::new(&parent), PlayerContent)?;
                    let Some(dir) = root.open_subdir(&path)? else {
                        continue;
                    };
                    dir
                }
            };
            let names = dir.metadata_dir().names_limited(budget)?;
            budget -= names.len();
            for name in names {
                if files == 0 || hits.len() == max_hits {
                    return Ok(hits);
                }
                let rel = format!("{parent}/{name}");
                if !valid_entry(&name, &rel) {
                    continue;
                }
                match dir.open_child_entry(&name)? {
                    BoundChildKind::Dir(_) => pending.push(rel),
                    BoundChildKind::File(file, len) => {
                        files -= 1;
                        self.search_file(
                            (file, len),
                            &rel,
                            &query,
                            case_insensitive,
                            max_hits,
                            &mut hits,
                        )?;
                    }
                    _ => {}
                }
            }
        }
        Ok(hits)
    }

    fn search_file(
        &self,
        (file, len): (std::fs::File, u64),
        rel_path: &str,
        query: &str,
        fold: bool,
        max_hits: usize,
        hits: &mut Vec<WorkspaceSearchHit>,
    ) -> DmcResult<()> {
        if len > WORKSPACE_MAX_TEXT_BYTES {
            return Ok(());
        }
        let mut bytes = Vec::with_capacity(len as usize);
        file.take(WORKSPACE_MAX_TEXT_BYTES + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > WORKSPACE_MAX_TEXT_BYTES {
            return Ok(());
        }
        let Ok(raw) = std::str::from_utf8(&bytes) else {
            return Ok(());
        };
        let text = self.redact(raw);
        for (index, line) in text.lines().enumerate() {
            if (fold && line.to_lowercase().contains(query)) || (!fold && line.contains(query)) {
                hits.push(WorkspaceSearchHit {
                    rel_path: rel_path.to_owned(),
                    line_number: index + 1,
                    text: line.to_owned(),
                });
                if hits.len() == max_hits {
                    break;
                }
            }
        }
        Ok(())
    }
}
fn valid_entry(name: &str, relative: &str) -> bool {
    !name.contains('\\') && sandbox_relative(Path::new(relative), PlayerContent).is_ok()
}

fn utf8(bytes: Vec<u8>) -> DmcResult<String> {
    String::from_utf8(bytes).map_err(|_| DmcError::invalid_params("Workspace file is not UTF-8"))
}

/// Match a literal edit, adapting LF-only multiline input to a consistently CRLF document.
pub(crate) fn replace_unique_text(text: &str, old: &str, new: &str) -> DmcResult<String> {
    let (crlf_old, crlf_new);
    let (old, new) = if old.contains('\n')
        && !old.contains('\r')
        && !new.contains('\r')
        && !text.contains(old)
        && text.split("\r\n").all(|part| !part.contains(['\r', '\n']))
    {
        crlf_old = old.replace('\n', "\r\n");
        crlf_new = new.replace('\n', "\r\n");
        (crlf_old.as_str(), crlf_new.as_str())
    } else {
        (old, new)
    };
    let (prefix, suffix) = text
        .split_once(old)
        .filter(|(_, suffix)| !old.is_empty() && !suffix.contains(old))
        .ok_or_else(|| DmcError::invalid_params("Expected exactly one matching text fragment"))?;
    Ok([prefix, new, suffix].concat())
}

fn ensure_text_limit(len: usize) -> DmcResult<()> {
    (len as u64 <= WORKSPACE_MAX_TEXT_BYTES)
        .then_some(())
        .ok_or_else(|| DmcError::invalid_params("Workspace content exceeds its text limit"))
}
