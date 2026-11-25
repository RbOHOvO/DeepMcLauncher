//! 先持久化分叉前缀及其产物，再原子发布完整的子会话。

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use dmc_core::security::Redactor;
use dmc_core::storage::{ArtifactStore, FsPaths};
use dmc_core::{DmcError, DmcResult};
use ulid::Ulid;

use super::{read, read_session};
use crate::diary::{
    now, redact_event, session_path, DiaryEvent, ForkOrigin, SessionDiary, SESSION_CREATION_LOCK,
};

/// 复制历史到指定节点（含），确认产物已就绪后原子发布会话；重试时复核已有前缀。
pub fn fork_session(
    src_path: &Path,
    from_seq: u64,
    new_session_id: &str,
    paths: &FsPaths,
    redactor: &Redactor,
) -> DmcResult<SessionDiary> {
    let events = read_session(src_path)?;
    let Some(DiaryEvent::SessionMeta {
        session_id, scope, ..
    }) = events.first()
    else {
        return Err(DmcError::invalid_params("会话封面缺失"));
    };
    if session_id.eq_ignore_ascii_case(new_session_id) {
        return Err(DmcError::invalid_params("分叉会话必须是独立会话。"));
    }
    let end = usize::try_from(from_seq)
        .ok()
        .filter(|index| *index < events.len())
        .ok_or_else(|| DmcError::invalid_params("分叉节点不存在"))?;
    let dest = session_path(paths, scope, new_session_id)?;
    let origin = ForkOrigin {
        session_id: session_id.clone(),
        from_seq,
    };
    let prefix = &events[1..=end];
    let _creation = SESSION_CREATION_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if dest.try_exists()? {
        let mut diary = SessionDiary::open(&dest, redactor, false)?;
        let (existing, torn_tail) = read(diary.file())?;
        if !matches!(&existing[0],
            DiaryEvent::SessionMeta { session_id, scope: actual_scope, forked_from: Some(actual), .. }
            if session_id == new_session_id && actual_scope == scope && actual == &origin)
            || !prefix_matches(&existing[1..], prefix, redactor)?
        {
            return Err(DmcError::conflict(
                "目标会话的分叉来源或历史前缀不完整或不匹配。",
            ));
        }
        let ids = existing[1..=end].iter().filter_map(artifact_id).collect();
        copy_artifacts(paths, session_id, new_session_id, ids)?;
        diary.resume_at(existing.len() as u64, torn_tail)?;
        return Ok(diary);
    }

    let temp = dest.with_file_name(format!(".fork-{}.tmp", Ulid::new()));
    let mut staged = SessionDiary::create_at(&temp, redactor)?;
    let result = (|| {
        let (_, cover) = staged.append_record(&DiaryEvent::SessionMeta {
            session_id: new_session_id.to_owned(),
            scope: scope.clone(),
            forked_from: Some(origin),
            created_at: now(),
        })?;
        serde_json::from_value::<DiaryEvent>(cover)?;
        let mut ids = BTreeSet::new();
        for event in prefix {
            let (_, record) = staged.append_record(event)?;
            let redacted = serde_json::from_value(record)?;
            if let Some(id) = artifact_id(&redacted) {
                ids.insert(id);
            }
        }
        staged.file().sync_all()?;
        copy_artifacts(paths, session_id, new_session_id, ids)?;
        Ok::<_, DmcError>(())
    })();
    drop(staged);
    let result = result.and_then(|()| publish(&temp, &dest));
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result?;
    let mut diary = SessionDiary::open(&dest, redactor, false)?;
    diary.resume_at(from_seq + 1, false)?;
    Ok(diary)
}

fn prefix_matches(
    existing: &[DiaryEvent],
    source: &[DiaryEvent],
    redactor: &Redactor,
) -> DmcResult<bool> {
    if existing.len() < source.len() {
        return Ok(false);
    }
    for (actual, original) in existing.iter().zip(source) {
        if actual != original && serde_json::to_value(actual)? != redact_event(redactor, original)?
        {
            return Ok(false);
        }
    }
    Ok(true)
}

fn artifact_id(event: &DiaryEvent) -> Option<String> {
    match event {
        DiaryEvent::ToolResult {
            artifact_id,
            content,
            ..
        } => artifact_id
            .as_deref()
            .or_else(|| {
                content
                    .get("artifact_id")
                    .and_then(serde_json::Value::as_str)
            })
            .map(str::to_owned),
        _ => None,
    }
}

fn copy_artifacts(
    paths: &FsPaths,
    source: &str,
    dest: &str,
    ids: BTreeSet<String>,
) -> DmcResult<()> {
    if !ids.is_empty() {
        let store = ArtifactStore::new(&paths.data_root);
        let ids: Vec<_> = ids.into_iter().collect();
        store.clone_artifacts_for_fork(source, dest, &ids)?;
        for id in ids {
            store.read_artifact_page(dest, &id, 0, 0)?;
        }
    }
    Ok(())
}

#[cfg(unix)]
fn publish(from: &Path, to: &Path) -> DmcResult<()> {
    fs::rename(from, to)?;
    let parent = to.parent().expect("分叉日记有父目录");
    fs::File::open(parent)?.sync_all()?;
    Ok(())
}

#[cfg(windows)]
fn publish(from: &Path, to: &Path) -> DmcResult<()> {
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "kernel32")]
    extern "system" {
        fn MoveFileExW(from: *const u16, to: *const u16, flags: u32) -> i32;
    }

    // 与核心目录发布一致，Windows 以写穿重命名持久化目录项。
    const MOVEFILE_WRITE_THROUGH: u32 = 0x8;
    let wide = |path: &Path| {
        path.as_os_str()
            .encode_wide()
            .chain([0])
            .collect::<Vec<_>>()
    };
    let (from, to) = (wide(from), wide(to));
    // SAFETY: 两个 UTF-16 路径均以 NUL 结尾，缓冲区在调用结束前有效。
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), MOVEFILE_WRITE_THROUGH) } == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}
