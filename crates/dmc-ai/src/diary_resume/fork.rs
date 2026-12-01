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
    now, publish_new_diary_file, redact_event, session_path, DiaryEvent, ForkOrigin, SessionDiary,
    SESSION_CREATION_LOCK,
};
use crate::plugins::McpToolSnapshot;

/// 复制历史到指定节点（含），确认产物已就绪后原子发布会话；重试时复核已有前缀。
pub fn fork_session(
    src_path: &Path,
    from_seq: u64,
    new_session_id: &str,
    paths: &FsPaths,
    redactor: &Redactor,
) -> DmcResult<SessionDiary> {
    fork_with_cover(src_path, from_seq, new_session_id, paths, redactor, || {
        Ok(None)
    })
}

/// 桌面分叉在新封面写入当前工具授权，后续历史行仍逐行保留原序号。
pub(crate) fn fork_session_with_tools(
    src_path: &Path,
    from_seq: u64,
    new_session_id: &str,
    paths: &FsPaths,
    redactor: &Redactor,
    freeze_tools: impl FnOnce() -> DmcResult<McpToolSnapshot>,
) -> DmcResult<SessionDiary> {
    fork_with_cover(src_path, from_seq, new_session_id, paths, redactor, || {
        freeze_tools().map(Some)
    })
}

fn fork_with_cover(
    src_path: &Path,
    from_seq: u64,
    new_session_id: &str,
    paths: &FsPaths,
    redactor: &Redactor,
    freeze_tools: impl FnOnce() -> DmcResult<Option<McpToolSnapshot>>,
) -> DmcResult<SessionDiary> {
    let events = read_session(src_path)?;
    let Some(DiaryEvent::SessionMeta {
        session_id,
        scope,
        mcp_tools: parent_tools,
        ..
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
    let prefix = if end == 0 { &[][..] } else { &events[1..=end] };
    let _creation = SESSION_CREATION_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    // 重试只验证来源和历史，不以此时的插件配置替换已发布分支的首轮授权。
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
        let ids = if end == 0 {
            BTreeSet::new()
        } else {
            existing[1..=end].iter().filter_map(artifact_id).collect()
        };
        let images = if end == 0 {
            Vec::new()
        } else {
            collect_images(&existing[1..=end])
        };
        copy_artifacts(paths, session_id, new_session_id, ids)?;
        crate::image_store::copy_session_images_for_fork(
            paths,
            session_id,
            new_session_id,
            &images,
        )?;
        diary.resume_at(existing.len() as u64, torn_tail)?;
        return Ok(diary);
    }

    let version = parent_tools
        .as_ref()
        .map(|s| s.builtin_catalog_version)
        .unwrap_or_default();
    // The offline fork has no live MCP grants. Its built-in vocabulary still follows its parent.
    let mcp_tools = freeze_tools()?
        .or_else(|| parent_tools.as_ref().map(|_| McpToolSnapshot::default()))
        .map(|mut snapshot| {
            snapshot.builtin_catalog_version = version;
            snapshot
        });
    let temp = dest.with_file_name(format!(".fork-{}.tmp", Ulid::new()));
    let mut staged = SessionDiary::create_at(&temp, redactor)?;
    let result = (|| {
        let (_, cover) = staged.append_record(&DiaryEvent::SessionMeta {
            session_id: new_session_id.to_owned(),
            scope: scope.clone(),
            forked_from: Some(origin),
            mcp_tools,
            created_at: now(),
        })?;
        serde_json::from_value::<DiaryEvent>(cover)?;
        let mut ids = BTreeSet::new();
        let mut images = Vec::new();
        for event in prefix {
            let (_, record) = staged.append_record(event)?;
            let redacted: DiaryEvent = serde_json::from_value(record)?;
            if let Some(id) = artifact_id(&redacted) {
                ids.insert(id);
            }
            if let DiaryEvent::UserInput {
                images: ref imgs, ..
            } = redacted
            {
                images.extend(imgs.iter().cloned());
            }
        }
        staged.file().sync_all()?;
        copy_artifacts(paths, session_id, new_session_id, ids)?;
        crate::image_store::copy_session_images_for_fork(
            paths,
            session_id,
            new_session_id,
            &images,
        )?;
        Ok::<_, DmcError>(())
    })();
    drop(staged);
    let result = result.and_then(|()| publish_new_diary_file(&temp, &dest));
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

fn collect_images(events: &[DiaryEvent]) -> Vec<crate::diary::ImageAttachmentRef> {
    events
        .iter()
        .filter_map(|e| match e {
            DiaryEvent::UserInput { images, .. } if !images.is_empty() => Some(images.clone()),
            _ => None,
        })
        .flatten()
        .collect()
}

fn artifact_id(event: &DiaryEvent) -> Option<String> {
    match event {
        DiaryEvent::ToolCommitted { result, .. } => artifact_id(result),
        DiaryEvent::ToolResult {
            artifact_id: Some(id),
            ..
        } => Some(id.clone()),
        _ => None,
    }
}

fn is_valid_artifact_id(id: &str) -> bool {
    id.strip_prefix("art_")
        .is_some_and(|raw| Ulid::from_string(raw).is_ok_and(|ulid| ulid.to_string() == raw))
}

fn copy_artifacts(
    paths: &FsPaths,
    source: &str,
    dest: &str,
    ids: BTreeSet<String>,
) -> DmcResult<()> {
    let ids: Vec<_> = ids
        .into_iter()
        .filter(|id| is_valid_artifact_id(id))
        .collect();
    if !ids.is_empty() {
        let store = ArtifactStore::new(&paths.data_root);
        let copied = store.clone_artifacts_for_fork(source, dest, &ids)?;
        for id in copied {
            store.read_artifact_page(dest, &id, 0, 0)?;
        }
    }
    Ok(())
}
