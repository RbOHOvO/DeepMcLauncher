//! 实例玩家工作区的有界文本读写、检索与父目录句柄约束。

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::api_endpoint::{digest_stream, replace_stream};
use super::metadata_dir::MetadataDir;
use super::paths::is_link;
use super::snapshots_io::fingerprint;
use crate::error::{DmcError, DmcResult, ErrorCode};
use crate::security::resolve_in_sandbox;
use crate::types::SandboxAccessMode::{self, PlayerContent};

/// 工作区文本默认字节上限（2 MiB）。
pub const WORKSPACE_MAX_TEXT_BYTES: u64 = 2 * 1024 * 1024;
const MAX_SCAN_ENTRIES: usize = 4096;
const MAX_SEARCH_HITS: usize = 500;

/// 一个玩家内容工作区。正式实例写入由调用方持有实例写锁并编排快照与修订号。
#[derive(Clone, Debug)]
pub struct WorkspaceStore {
    root: PathBuf,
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
        Self { root: root.into() }
    }

    /// 列出允许目录下的直接子项。
    pub fn list_dir(&self, rel_path: &str) -> DmcResult<Vec<WorkspaceEntry>> {
        let path = resolve_in_sandbox(&self.root, rel_path, PlayerContent)?;
        let mut entries = fs::read_dir(path)?
            .map(|entry| self.entry(rel_path, entry?))
            .filter_map(Result::transpose)
            .collect::<DmcResult<Vec<_>>>()?;
        entries.sort_unstable_by(|a, b| a.rel_path.cmp(&b.rel_path));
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
        let file = BoundFile::resolve(&self.root, rel_path, PlayerContent, false)?;
        let text = utf8(file.read(max_bytes.unwrap_or(WORKSPACE_MAX_TEXT_BYTES))?)?;
        Ok(text
            .split_inclusive('\n')
            .skip(offset_line)
            .take(limit_lines)
            .collect())
    }

    /// 原子创建或替换 UTF-8 文本，返回写入前后的指纹。
    pub fn write_text(&self, rel_path: &str, text: &str) -> DmcResult<WorkspaceWriteOutcome> {
        let file = BoundFile::resolve(&self.root, rel_path, PlayerContent, true)?;
        let before_sha256 = file
            .open()?
            .map(|(file, _)| digest_stream(file, io::sink()))
            .transpose()?
            .map(|(sha, _)| sha);
        file.replace(text.as_bytes())?;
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
        let file = BoundFile::resolve(&self.root, rel_path, PlayerContent, false)?;
        let text = utf8(file.read(WORKSPACE_MAX_TEXT_BYTES)?)?;
        if old.is_empty() || text.match_indices(old).take(2).count() != 1 {
            return Err(DmcError::invalid_params(
                "Expected exactly one matching text fragment",
            ));
        }
        let updated = text.replacen(old, new, 1);
        file.replace(updated.as_bytes())?;
        Ok(WorkspaceWriteOutcome {
            before_sha256: Some(fingerprint(text.as_bytes())),
            after_sha256: fingerprint(updated.as_bytes()),
        })
    }

    /// 删除允许路径下的普通文件。
    pub fn delete_entry(&self, rel_path: &str) -> DmcResult<()> {
        let file = BoundFile::resolve(&self.root, rel_path, PlayerContent, false)?;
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
        let path = resolve_in_sandbox(&self.root, rel_path, PlayerContent)?;
        let (mut files, mut budget) = (max_files.min(MAX_SCAN_ENTRIES), MAX_SCAN_ENTRIES);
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
        if !path.is_dir() {
            self.search_file(rel_path, &query, case_insensitive, max_hits, &mut hits)?;
            return Ok(hits);
        }
        let mut pending = vec![(rel_path.to_owned(), fs::read_dir(path)?)];
        while files > 0 && budget > 0 && hits.len() < max_hits {
            let Some((parent, entries)) = pending.last_mut() else {
                break;
            };
            let Some(entry) = entries.next() else {
                pending.pop();
                continue;
            };
            budget -= 1;
            let Some(entry) = self.entry(parent, entry?)? else {
                continue;
            };
            if entry.is_dir {
                let path = resolve_in_sandbox(&self.root, &entry.rel_path, PlayerContent)?;
                pending.push((entry.rel_path, fs::read_dir(path)?));
            } else {
                files -= 1;
                self.search_file(
                    &entry.rel_path,
                    &query,
                    case_insensitive,
                    max_hits,
                    &mut hits,
                )?;
            }
        }
        Ok(hits)
    }

    fn entry(&self, parent: &str, entry: fs::DirEntry) -> DmcResult<Option<WorkspaceEntry>> {
        let name = entry.file_name();
        let Some(name) = name.to_str().filter(|name| !name.contains('\\')) else {
            return Ok(None);
        };
        let meta = fs::symlink_metadata(entry.path())?;
        let rel_path = format!("{parent}/{name}");
        if is_link(&meta)
            || !(meta.is_dir() || meta.is_file())
            || resolve_in_sandbox(&self.root, &rel_path, PlayerContent).is_err()
        {
            return Ok(None);
        }
        Ok(Some(WorkspaceEntry {
            rel_path,
            is_dir: meta.is_dir(),
        }))
    }

    fn search_file(
        &self,
        rel_path: &str,
        query: &str,
        fold: bool,
        max_hits: usize,
        hits: &mut Vec<WorkspaceSearchHit>,
    ) -> DmcResult<()> {
        let file = BoundFile::resolve(&self.root, rel_path, PlayerContent, false)?;
        let bytes = match file.read(WORKSPACE_MAX_TEXT_BYTES) {
            Ok(bytes) => bytes,
            Err(err) if matches!(err.code, ErrorCode::InvalidParams | ErrorCode::NotFound) => {
                return Ok(())
            }
            Err(err) => return Err(err),
        };
        let Ok(text) = std::str::from_utf8(&bytes) else {
            return Ok(());
        };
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
fn utf8(bytes: Vec<u8>) -> DmcResult<String> {
    String::from_utf8(bytes).map_err(|_| DmcError::invalid_params("Workspace file is not UTF-8"))
}

/// 在已验证父目录下按单段名称操作文件。
pub(super) struct BoundFile {
    dir: Rc<MetadataDir>,
    name: String,
    path: PathBuf,
}

impl BoundFile {
    pub(super) fn new(dir: Rc<MetadataDir>, path: PathBuf) -> DmcResult<Self> {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| DmcError::invalid_params("Invalid target filename"))?
            .to_owned();
        Ok(Self { dir, name, path })
    }

    pub(super) fn from_path(path: &Path) -> DmcResult<Self> {
        let dir = path
            .parent()
            .filter(|p| *p != Path::new(""))
            .unwrap_or(Path::new("."));
        Self::new(Rc::new(MetadataDir::open(dir)?), path.to_owned())
    }

    pub(super) fn resolve(
        root: &Path,
        rel: &str,
        mode: SandboxAccessMode,
        create: bool,
    ) -> DmcResult<Self> {
        let root = root.canonicalize()?;
        let path = resolve_in_sandbox(&root, rel, mode)?;
        let relative = path
            .strip_prefix(&root)
            .map_err(|_| DmcError::sandbox_violation("Invalid sandbox target"))?;
        let mut dir = Rc::new(MetadataDir::open(&root)?);
        for component in relative.parent().into_iter().flat_map(Path::iter) {
            let name = component
                .to_str()
                .ok_or_else(|| DmcError::invalid_params("Invalid directory name"))?;
            dir = if create {
                dir.ensure_child(name)?
            } else {
                Rc::new(dir.child(name)?)
            };
        }
        Self::new(dir, path)
    }

    pub(super) fn open(&self) -> DmcResult<Option<(File, u64)>> {
        match self.dir.open_file(&self.name) {
            Ok(file) => Ok(Some(file)),
            Err(err) if err.code == ErrorCode::NotFound => Ok(None),
            Err(err) => Err(err),
        }
    }

    pub(super) fn read(&self, limit: u64) -> DmcResult<Vec<u8>> {
        self.dir.read_bounded(&self.name, limit)
    }

    pub(super) fn replace(&self, bytes: &[u8]) -> DmcResult<()> {
        self.dir.replace(&self.name, bytes)
    }

    pub(super) fn unlink(&self) -> DmcResult<()> {
        self.dir.unlink(&self.name)
    }

    pub(super) fn replace_stream(
        &self,
        write: impl FnOnce(&mut File) -> DmcResult<()>,
    ) -> DmcResult<()> {
        replace_stream(&self.dir, &self.path, write)
    }
}

pub(super) fn safe_path(root: &Path, rel: &str) -> DmcResult<PathBuf> {
    let path = resolve_in_sandbox(root, rel, SandboxAccessMode::CoreInternal)?;
    if rel != "instance.toml" {
        resolve_in_sandbox(root, rel, PlayerContent)?;
    }
    (path == root.canonicalize()?.join(rel))
        .then_some(path)
        .ok_or_else(|| DmcError::sandbox_violation("Snapshot path is an alias"))
}

pub(super) fn target(root: &Path, rel: &str, create: bool) -> DmcResult<BoundFile> {
    safe_path(root, rel)?;
    BoundFile::resolve(root, rel, SandboxAccessMode::CoreInternal, create)
}

pub(super) fn open_target(root: &Path, rel: &str) -> DmcResult<Option<(File, u64)>> {
    match target(root, rel, false) {
        Err(e) if e.code == ErrorCode::NotFound => Ok(None),
        result => result?.open(),
    }
}

pub(super) fn current_sha(root: &Path, rel: &str) -> DmcResult<Option<String>> {
    open_target(root, rel)?
        .map(|(f, _)| digest_stream(f, io::sink()).map(|(sha, _)| sha))
        .transpose()
}

pub(super) fn mod_path(rel: &str) -> bool {
    rel.starts_with("mods/") && rel.len() > 5 && !rel.contains('\\')
}

pub(super) fn scan_files(root: &Path, dirs: &[&str], singles: &[&str]) -> DmcResult<Vec<String>> {
    let mut files = Vec::new();
    let mut pending = dirs
        .iter()
        .chain(singles)
        .map(|rel| (*rel).to_owned())
        .collect::<Vec<_>>();
    while let Some(rel) = pending.pop() {
        let path = root.join(&rel);
        let meta = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => return Err(err.into()),
        };
        if is_link(&meta) {
            continue;
        }
        if meta.is_dir() && !singles.contains(&rel.as_str()) {
            for entry in fs::read_dir(path)? {
                let name = entry?.file_name();
                let name = name
                    .to_str()
                    .filter(|name| !name.contains('\\'))
                    .ok_or_else(|| DmcError::invalid_params("Unsupported snapshot filename"))?;
                pending.push(format!("{rel}/{name}"));
            }
        } else if meta.is_file() {
            files.push(rel);
        }
    }
    files.sort_unstable();
    Ok(files)
}

pub(super) fn instance_id_at(root: &Path) -> DmcResult<String> {
    root.canonicalize()?
        .file_name()
        .and_then(|id| id.to_str())
        .map(str::to_owned)
        .ok_or_else(|| DmcError::invalid_params("Missing instance id"))
}
