//! Cache the latest durable undo anchor for the selected session without locking its writer.
use super::reader::{open_regular, scan};
use crate::diary::{DiaryEvent, SessionScope};
use crate::presets::FileStamp;
use crate::undo::TurnSnapshotRef;
use dmc_core::{DmcError, DmcResult};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

#[derive(Default)]
pub(crate) struct UndoAnchorCache(Mutex<Option<CachedAnchor>>);

struct CachedAnchor {
    path: PathBuf,
    stamp: FileStamp,
    anchor: Option<TurnSnapshotRef>,
    local: bool,
}

impl UndoAnchorCache {
    pub(crate) fn read(
        &self,
        path: &Path,
        scope: &SessionScope,
        id: &str,
    ) -> DmcResult<(Option<TurnSnapshotRef>, bool)> {
        let file = open_regular(path)?;
        let stamp = FileStamp::read(&file);
        if let Some(ref stamp) = stamp {
            let cached = self.0.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(cached) = cached
                .as_ref()
                .filter(|v| v.path == path && &v.stamp == stamp)
            {
                return Ok((cached.anchor.clone(), cached.local));
            }
        }
        let len = file.metadata()?.len();
        let mut seq = 0u64;
        let mut fork_end = None;
        let mut matched = false;
        let mut latest = (None, false);
        scan((&file).take(len), 0, |event| {
            match event {
                DiaryEvent::SessionMeta {
                    scope: actual,
                    session_id,
                    forked_from,
                    ..
                } => {
                    matched = actual == *scope && session_id == id;
                    fork_end = forked_from.map(|origin| origin.from_seq);
                }
                DiaryEvent::TurnSnapshotRef(anchor) => {
                    latest = (Some(anchor), fork_end.is_none_or(|end| seq > end))
                }
                _ => {}
            }
            seq += 1;
        })?;
        if !matched {
            return Err(DmcError::sandbox_violation("会话封面与可信作用域不符"));
        }
        if let Some(stamp) = stamp.filter(|s| FileStamp::read(&file).as_ref() == Some(s)) {
            *self.0.lock().unwrap_or_else(|e| e.into_inner()) = Some(CachedAnchor {
                path: path.to_owned(),
                stamp,
                anchor: latest.0.clone(),
                local: latest.1,
            });
        }
        Ok(latest)
    }
}
