//! 父目录句柄绑定的实例文件读写与快照树扫描辅助工具。

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use crate::error::{DmcError, DmcResult, ErrorCode};
use crate::security::resolve_in_sandbox;
use crate::storage::api_endpoint::{digest_stream, replace_stream};
use crate::storage::dir_handle::BoundDir;
use crate::storage::metadata_dir::{BoundEntry, MetadataDir};
use crate::storage::paths::is_link;
use crate::types::SandboxAccessMode::{self, PlayerContent};

/// 在已验证父目录下按单段名称操作文件。
pub(in crate::storage) struct BoundFile {
    dir: Rc<MetadataDir>,
    name: String,
    path: PathBuf,
}

impl BoundFile {
    pub(in crate::storage) fn new(dir: Rc<MetadataDir>, path: PathBuf) -> DmcResult<Self> {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| DmcError::invalid_params("Invalid target filename"))?
            .to_owned();
        Ok(Self { dir, name, path })
    }

    pub(in crate::storage) fn from_path(path: &Path) -> DmcResult<Self> {
        let dir = path
            .parent()
            .filter(|p| *p != Path::new(""))
            .unwrap_or(Path::new("."));
        Self::new(Rc::new(MetadataDir::open(dir)?), path.to_owned())
    }

    pub(in crate::storage) fn resolve(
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

    pub(in crate::storage) fn open(&self) -> DmcResult<Option<(File, u64)>> {
        match self.dir.open_file(&self.name) {
            Ok(file) => Ok(Some(file)),
            Err(err) if err.code == ErrorCode::NotFound => Ok(None),
            Err(err) => Err(err),
        }
    }

    pub(in crate::storage) fn read(&self, limit: u64) -> DmcResult<Vec<u8>> {
        self.dir.read_bounded(&self.name, limit)
    }

    pub(in crate::storage) fn replace(&self, bytes: &[u8]) -> DmcResult<()> {
        self.dir.replace(&self.name, bytes)
    }

    pub(in crate::storage) fn unlink(&self) -> DmcResult<()> {
        self.dir.unlink(&self.name)
    }

    pub(in crate::storage) fn replace_stream(
        &self,
        write: impl FnOnce(&mut File) -> DmcResult<()>,
    ) -> DmcResult<()> {
        replace_stream(&self.dir, &self.path, write)
    }
}

pub(in crate::storage) fn safe_path(root: &Path, rel: &str) -> DmcResult<PathBuf> {
    let path = resolve_in_sandbox(root, rel, SandboxAccessMode::CoreInternal)?;
    if rel != "instance.toml" {
        resolve_in_sandbox(root, rel, PlayerContent)?;
    }
    (path == root.canonicalize()?.join(rel))
        .then_some(path)
        .ok_or_else(|| DmcError::sandbox_violation("Snapshot path is an alias"))
}

pub(in crate::storage) fn target(root: &Path, rel: &str, create: bool) -> DmcResult<BoundFile> {
    safe_path(root, rel)?;
    BoundFile::resolve(root, rel, SandboxAccessMode::CoreInternal, create)
}

pub(in crate::storage) fn open_target(root: &Path, rel: &str) -> DmcResult<Option<(File, u64)>> {
    match target(root, rel, false) {
        Err(e) if e.code == ErrorCode::NotFound => Ok(None),
        result => result?.open(),
    }
}

pub(in crate::storage) fn current_sha(root: &Path, rel: &str) -> DmcResult<Option<String>> {
    open_target(root, rel)?
        .map(|(f, _)| digest_stream(f, io::sink()).map(|(sha, _)| sha))
        .transpose()
}

pub(in crate::storage) fn mod_path(rel: &str) -> bool {
    rel.starts_with("mods/") && rel.len() > 5 && !rel.contains('\\')
}

pub(in crate::storage) fn pack_path(rel: &str) -> bool {
    rel.split_once('/').is_some_and(|(dir, rest)| {
        matches!(dir, "datapacks" | "resourcepacks" | "shaderpacks")
            && !rest.is_empty()
            && rest
                .split('/')
                .all(|p| !matches!(p, "" | "." | "..") && !p.contains('\\'))
    })
}

pub(in crate::storage) fn scan_files(
    root: &Path,
    dirs: &[&str],
    singles: &[&str],
) -> DmcResult<Vec<String>> {
    let mut files = Vec::new();
    let mut pending: Vec<_> = dirs
        .iter()
        .chain(singles)
        .map(|r| (*r).to_owned())
        .collect();
    while let Some(rel) = pending.pop() {
        if rel == ".dmc/PROJECT.md"
            && fs::symlink_metadata(root.join(".dmc")).is_ok_and(|m| is_link(&m))
        {
            continue;
        }
        let meta = match fs::symlink_metadata(root.join(&rel)) {
            Ok(meta) => meta,
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => return Err(err.into()),
        };
        if is_link(&meta) {
            continue;
        }
        if meta.is_dir() && !singles.contains(&rel.as_str()) {
            for entry in fs::read_dir(root.join(&rel))? {
                let name = entry?.file_name();
                let name = name
                    .to_str()
                    .filter(|n| !n.contains('\\'))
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

/// 通过已绑定实例根句柄逐段打开相对路径普通文件，绝不按路径字符串重新打开根目录。
pub(in crate::storage) fn open_target_bound(
    bound: &BoundDir,
    rel: &str,
) -> DmcResult<Option<(File, u64)>> {
    if rel.is_empty()
        || rel.contains('\\')
        || rel.split('/').any(|seg| matches!(seg, "" | "." | ".."))
    {
        return Err(DmcError::sandbox_violation(
            "Invalid snapshot relative path",
        ));
    }
    match bound.target(Path::new(rel), false) {
        Err(err) if err.code == ErrorCode::NotFound => Ok(None),
        result => result?.open(),
    }
}

/// 全程从已绑定实例根句柄遍历真实子目录与单文件，跳过软链且不按路径重新打开根目录。
pub(in crate::storage) fn scan_files_bound(
    bound: &BoundDir,
    dirs: &[&str],
    singles: &[&str],
) -> DmcResult<Vec<String>> {
    let root = bound.metadata_dir();
    let mut files = Vec::new();
    for single in singles {
        let mut parts = single.split('/').peekable();
        let mut current: Option<MetadataDir> = None;
        let mut exists = false;
        while let Some(part) = parts.next() {
            let parent = current.as_ref().unwrap_or(root);
            if parts.peek().is_none() {
                exists = matches!(parent.open_entry(part)?, BoundEntry::File);
            } else {
                match parent.open_entry(part)? {
                    BoundEntry::Dir(dir) => current = Some(dir),
                    BoundEntry::Missing | BoundEntry::Skipped | BoundEntry::File => break,
                }
            }
        }
        if exists {
            files.push((*single).to_owned());
        }
    }
    let mut stack: Vec<(String, MetadataDir)> = Vec::new();
    for dir_name in dirs {
        if let BoundEntry::Dir(dir) = root.open_entry(dir_name)? {
            stack.push(((*dir_name).to_owned(), dir));
        }
    }
    while let Some((prefix, dir)) = stack.pop() {
        for name in dir.names()? {
            if name.contains('\\') {
                return Err(DmcError::invalid_params("Unsupported snapshot filename"));
            }
            let rel = format!("{prefix}/{name}");
            match dir.open_entry(&name)? {
                BoundEntry::Dir(child) => stack.push((rel, child)),
                BoundEntry::File => files.push(rel),
                BoundEntry::Missing | BoundEntry::Skipped => {}
            }
        }
    }
    files.sort_unstable();
    Ok(files)
}

pub(in crate::storage) fn instance_id_at(root: &Path) -> DmcResult<String> {
    root.canonicalize()?
        .file_name()
        .and_then(|id| id.to_str())
        .map(str::to_owned)
        .ok_or_else(|| DmcError::invalid_params("Missing instance id"))
}
