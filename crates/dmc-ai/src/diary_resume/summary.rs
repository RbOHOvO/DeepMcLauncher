//! 逐行提取会话摘要；按作用域、文件名、文件身份、长度及修改时间复用扫描结果。

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use dmc_core::DmcResult;

use super::reader::{open_regular, scan};
use crate::desktop_schema::AiSessionSummary;
use crate::diary::{DiaryEvent, SessionScope};
use crate::file_identity::identity;

#[derive(PartialEq, Eq)]
struct FileStamp {
    identity: (u64, u64),
    len: u64,
    modified: Option<SystemTime>,
}

impl FileStamp {
    fn read(file: &File) -> DmcResult<Self> {
        let meta = file.metadata()?;
        Ok(Self {
            identity: identity(file)?,
            len: meta.len(),
            modified: meta.modified().ok(),
        })
    }
}

/// 桌面桥接实例共享的会话列表缓存；每个文件至多保留一个摘要。
#[derive(Default)]
pub(crate) struct SummaryCache {
    pub(crate) undo_anchor: super::undo_status::UndoAnchorCache,
    entries: Mutex<BTreeMap<PathBuf, (FileStamp, AiSessionSummary)>>,
    #[cfg(test)]
    scans: std::sync::atomic::AtomicUsize,
}

impl SummaryCache {
    /// 枚举真实文件，清除已删除的缓存并稳定排序。
    pub(crate) fn list(
        &self,
        dir: &Path,
        scope: &SessionScope,
    ) -> DmcResult<Vec<AiSessionSummary>> {
        let mut out = Vec::new();
        let mut seen = BTreeSet::new();
        if dir.try_exists()? {
            for entry in fs::read_dir(dir)? {
                let entry = entry?;
                let path = entry.path();
                if path.extension().is_none_or(|ext| ext != "jsonl")
                    || !entry.file_type()?.is_file()
                {
                    continue;
                }
                if let Ok(Some(summary)) = self.summary(&path, scope) {
                    seen.insert(path);
                    out.push(summary);
                }
            }
        }
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|path, _| path.parent() != Some(dir) || seen.contains(path));
        out.sort_by(|a, b| {
            b.modified_at
                .cmp(&a.modified_at)
                .then_with(|| b.session_id.cmp(&a.session_id))
        });
        Ok(out)
    }

    fn cached(
        &self,
        path: &Path,
        scope: &SessionScope,
        stamp: &FileStamp,
    ) -> Option<AiSessionSummary> {
        let cache = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let (old, summary) = cache.get(path)?;
        (stamp.modified.is_some() && old == stamp && scope == &summary.scope)
            .then(|| summary.clone())
    }

    fn summary(&self, path: &Path, scope: &SessionScope) -> DmcResult<Option<AiSessionSummary>> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let meta = fs::symlink_metadata(path)?;
            let stamp = FileStamp {
                identity: (meta.dev(), meta.ino()),
                len: meta.len(),
                modified: meta.modified().ok(),
            };
            if meta.is_file() {
                if let Some(cached) = self.cached(path, scope, &stamp) {
                    return Ok(Some(cached));
                }
            }
        }
        let file = open_regular(path)?;
        let stamp = FileStamp::read(&file)?;
        #[cfg(windows)]
        if let Some(cached) = self.cached(path, scope, &stamp) {
            return Ok(Some(cached));
        }
        #[cfg(test)]
        self.scans
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut summary = None;
        scan((&file).take(stamp.len), 0, |event| {
            match event {
                DiaryEvent::SessionMeta {
                    session_id,
                    scope,
                    created_at,
                    forked_from,
                    ..
                } => {
                    let modified_at = stamp
                        .modified
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .and_then(|d| i64::try_from(d.as_millis()).ok())
                        .unwrap_or(created_at);
                    summary = Some(AiSessionSummary {
                        session_id,
                        scope,
                        forked_from,
                        created_at,
                        modified_at,
                        event_count: 0,
                        last_user_preview: None,
                    });
                }
                DiaryEvent::UserInput { text, .. } => {
                    if let Some(item) = summary.as_mut() {
                        let preview = item.last_user_preview.get_or_insert_with(String::new);
                        preview.clear();
                        let end = if text.len() <= 120 {
                            text.len()
                        } else {
                            text.char_indices().nth(120).map_or(text.len(), |(i, _)| i)
                        };
                        preview.push_str(&text[..end]);
                    }
                }
                _ => {}
            }
            if let Some(item) = summary.as_mut() {
                item.event_count += 1;
            }
        })?;
        let summary = summary.filter(|item| &item.scope == scope);
        if let Some(item) = &summary {
            if FileStamp::read(&file)? == stamp {
                self.entries
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(path.to_owned(), (stamp, item.clone()));
            }
        }
        Ok(summary)
    }
}

#[cfg(test)]
mod tests;
