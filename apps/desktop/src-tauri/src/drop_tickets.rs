//! 管理原生拖放的一次性票据，按有效期与容量回收暂存副本。

#[path = "drop_stage.rs"]
mod stage;

use std::collections::VecDeque;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use dmc_core::{DmcError, DmcResult};
use tokio_util::sync::CancellationToken;
use ulid::Ulid;

pub(crate) use stage::{DropTicket, StagedDropFile};

use crate::fs_nofollow::{is_symlink_or_reparse, open_regular_nofollow};

/// 单批次与近期拖放票据容量上限。
pub(crate) const MAX_DROPPED_TICKETS: usize = 256;
/// 拖放票据有效期（5 分钟）。
pub(crate) const DROP_TICKET_TTL: Duration = Duration::from_secs(300);
/// 票据池缓存的未消费暂存总字节上限（2 GiB）。
const MAX_TOTAL_STAGED_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// 后台过期票据与暂存清理周期。
const SWEEP_INTERVAL: Duration = Duration::from_secs(30);

/// 纯词法规范化拖放路径（消除 `.` 与多余分隔符，不跟随符号链接）。
pub(crate) fn normalize_dropped_path(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        if component != Component::CurDir {
            normalized.push(component.as_os_str());
        }
    }
    normalized
}

/// 进程内短期一次性拖放票据池。
pub(crate) struct DropTicketStore {
    staging_root: PathBuf,
    tickets: Mutex<VecDeque<DropTicket>>,
}

impl DropTicketStore {
    pub(crate) fn new(app_dir: &Path) -> Self {
        let staging_root = app_dir.join("run").join("drop_staging");
        let _ = fs::remove_dir_all(&staging_root);
        Self {
            staging_root,
            tickets: Mutex::new(VecDeque::new()),
        }
    }

    /// 启动绑定宿主 `shutdown` 的后台周期清理任务，及时回收过期暂存大文件与源句柄。
    pub(crate) fn spawn_sweeper(self: &Arc<Self>, shutdown: CancellationToken) {
        let store = Arc::clone(self);
        tauri::async_runtime::spawn(async move {
            loop {
                tokio::select! {
                    () = shutdown.cancelled() => break,
                    () = tokio::time::sleep(SWEEP_INTERVAL) => {
                        store.sweep_expired_at(Instant::now());
                    }
                }
            }
        });
    }

    pub(crate) fn sweep_expired_at(&self, now: Instant) {
        let mut guard = self.tickets.lock().unwrap_or_else(|e| e.into_inner());
        guard.retain(|t| !t.is_expired_at(now));
    }

    fn enforce_staged_quota_locked(guard: &mut VecDeque<DropTicket>, keep_id: &str) {
        let mut total: u64 = guard
            .iter()
            .filter_map(|t| {
                t.staged_slot
                    .cached
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .as_ref()
                    .map(|s| s.size_bytes)
            })
            .sum();
        if total <= MAX_TOTAL_STAGED_BYTES {
            return;
        }
        for ticket in guard.iter() {
            if total <= MAX_TOTAL_STAGED_BYTES {
                break;
            }
            if ticket.id == keep_id {
                continue;
            }
            let mut slot = ticket
                .staged_slot
                .cached
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(evicted) = slot.take() {
                total = total.saturating_sub(evicted.size_bytes);
            }
        }
    }

    /// 为原生窗口拖放事件登记一次性短期票据（仅接受存在的普通非链接文件）。
    pub(crate) fn record_dropped_paths(&self, paths: &[PathBuf]) -> bool {
        self.record_dropped_paths_at(paths, Instant::now())
    }

    pub(crate) fn record_dropped_paths_at(&self, paths: &[PathBuf], now: Instant) -> bool {
        let mut recorded = false;
        let mut guard = self.tickets.lock().unwrap_or_else(|e| e.into_inner());
        guard.retain(|t| !t.is_expired_at(now));
        for path in paths {
            if record_ticket(&mut guard, path, now) {
                recorded = true;
            }
        }
        while guard.len() > MAX_DROPPED_TICKETS {
            guard.pop_front();
        }
        recorded
    }

    /// 预检阶段获取并缓存同一张票据的私有暂存副本（单票据串行物化，超出 2 GiB 总配额时淘汰旧缓存）。
    pub(crate) fn stage_for_inspect(&self, path: &Path) -> DmcResult<Arc<StagedDropFile>> {
        let normalized = normalize_dropped_path(path);
        if normalized.as_os_str().is_empty() {
            return Err(DmcError::sandbox_violation("拖放路径无效。"));
        }
        let now = Instant::now();
        let ticket = {
            let mut guard = self.tickets.lock().unwrap_or_else(|e| e.into_inner());
            guard.retain(|t| !t.is_expired_at(now));
            guard
                .iter()
                .find(|t| t.normalized_path == normalized)
                .cloned()
                .ok_or_else(|| {
                    DmcError::sandbox_violation("仅允许预检通过系统近期拖放进入窗口的整合包文件。")
                })?
        };
        // 单张票据自行串行化拷贝，暂存大文件期间其他拖放仍可获取票据池锁。
        let staged = ticket.materialize(&self.staging_root)?;
        let mut guard = self.tickets.lock().unwrap_or_else(|e| e.into_inner());
        guard.retain(|t| !t.is_expired_at(Instant::now()));
        Self::enforce_staged_quota_locked(&mut guard, &ticket.id);
        Ok(staged)
    }

    /// 单文件导入原子消费票据（消费后再次调用立即拒绝）。
    pub(crate) fn consume_one(&self, path: &Path) -> DmcResult<DropTicket> {
        let normalized = normalize_dropped_path(path);
        if normalized.as_os_str().is_empty() {
            return Err(DmcError::sandbox_violation("拖放路径无效。"));
        }
        let now = Instant::now();
        let mut guard = self.tickets.lock().unwrap_or_else(|e| e.into_inner());
        guard.retain(|t| !t.is_expired_at(now));
        let pos = guard
            .iter()
            .position(|t| t.normalized_path == normalized)
            .ok_or_else(|| {
                DmcError::sandbox_violation("仅允许一次性导入通过系统近期拖放进入窗口的文件。")
            })?;
        guard
            .remove(pos)
            .ok_or_else(|| DmcError::internal("拖放票据状态不一致。"))
    }

    /// 批量文件导入全有或全无原子消费票据（重复路径仅消费一次，未授权或过期则整批拒绝）。
    pub(crate) fn consume_batch(&self, paths: &[PathBuf]) -> DmcResult<Vec<DropTicket>> {
        if paths.is_empty() {
            return Err(DmcError::invalid_params("至少需要拖放一个文件。"));
        }
        let mut normalized_list = Vec::with_capacity(paths.len());
        for p in paths {
            let norm = normalize_dropped_path(p);
            if norm.as_os_str().is_empty() {
                return Err(DmcError::sandbox_violation("拖放路径无效。"));
            }
            if !normalized_list.contains(&norm) {
                normalized_list.push(norm);
            }
        }
        let now = Instant::now();
        let mut guard = self.tickets.lock().unwrap_or_else(|e| e.into_inner());
        guard.retain(|t| !t.is_expired_at(now));
        let all_present = normalized_list
            .iter()
            .all(|norm| guard.iter().any(|t| t.normalized_path == *norm));
        if !all_present {
            return Err(DmcError::sandbox_violation(
                "仅允许一次性导入通过系统近期拖放进入窗口的文件。",
            ));
        }
        let mut out = Vec::with_capacity(normalized_list.len());
        for norm in normalized_list {
            let position = guard
                .iter()
                .position(|ticket| ticket.normalized_path == norm);
            if let Some(ticket) = position.and_then(|pos| guard.remove(pos)) {
                out.push(ticket);
            }
        }
        Ok(out)
    }

    pub(crate) fn staging_root(&self) -> &Path {
        &self.staging_root
    }

    pub(crate) fn clear(&self) {
        self.tickets
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        // Active imports own their staged copies through Arc<StagedDropFile>.
        // A non-empty root may also contain a copy still being materialized.
        let _ = fs::remove_dir(&self.staging_root);
    }

    #[cfg(test)]
    pub(crate) fn len_at(&self, now: Instant) -> usize {
        let mut guard = self.tickets.lock().unwrap_or_else(|e| e.into_inner());
        guard.retain(|t| !t.is_expired_at(now));
        guard.len()
    }

    #[cfg(test)]
    pub(crate) fn has_valid_ticket_at(&self, path: &Path, now: Instant) -> bool {
        let normalized = normalize_dropped_path(path);
        if normalized.as_os_str().is_empty() {
            return false;
        }
        let mut guard = self.tickets.lock().unwrap_or_else(|e| e.into_inner());
        guard.retain(|t| !t.is_expired_at(now));
        guard.iter().any(|t| t.normalized_path == normalized)
    }
}

fn record_ticket(tickets: &mut VecDeque<DropTicket>, raw: &Path, now: Instant) -> bool {
    let normalized = normalize_dropped_path(raw);
    let Some(file_name) = dropped_file_name(&normalized) else {
        return false;
    };
    let Ok((file, meta)) = open_regular_nofollow(&normalized) else {
        tickets.retain(|t| t.normalized_path != normalized);
        return false;
    };
    if fs::symlink_metadata(&normalized)
        .ok()
        .is_none_or(|sm| is_symlink_or_reparse(&sm) || !sm.is_file())
    {
        tickets.retain(|t| t.normalized_path != normalized);
        return false;
    }
    #[cfg(unix)]
    let expected_dev_ino = {
        use std::os::unix::fs::MetadataExt;
        let Ok(sm) = fs::symlink_metadata(&normalized) else {
            return false;
        };
        if (sm.dev(), sm.ino()) != (meta.dev(), meta.ino()) {
            return false;
        }
        (meta.dev(), meta.ino())
    };
    if let Some(pos) = tickets
        .iter()
        .position(|existing| existing.normalized_path == normalized)
    {
        tickets.remove(pos);
    }
    tickets.push_back(DropTicket {
        id: format!("drop_{}", Ulid::new()),
        normalized_path: normalized,
        file_name,
        file: Arc::new(file),
        expected_len: meta.len(),
        expected_modified: meta.modified().ok(),
        #[cfg(unix)]
        expected_dev_ino,
        issued_at: now,
        staged_slot: Arc::default(),
    });
    true
}

fn dropped_file_name(path: &Path) -> Option<String> {
    path.file_name()
        .and_then(|name| name.to_str())
        .map(str::trim)
        .filter(|name| {
            !name.is_empty() && *name != "." && *name != ".." && !name.contains(['/', '\\', '\0'])
        })
        .map(str::to_owned)
}
