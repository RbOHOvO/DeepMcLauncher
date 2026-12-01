//! 验证会话作用域、保持开聊快照并开启或闭合日记。

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use dmc_core::content::inspector::InspectionReport;
use dmc_core::storage::validate_id;
use dmc_core::{DmcError, DmcResult, ErrorCode};

use super::AiWorkbench;
use crate::diary::{session_path, DiaryEvent, SessionScope};
use crate::diary_resume::{self, ResumedSession};
use crate::prompt::HostSummary;

static SESSION_SCOPE_LOCK: Mutex<()> = Mutex::new(());

impl AiWorkbench {
    /// Resolve the selected template once while the desktop turn guard owns the session.
    pub(crate) async fn resolve_turn_preset(
        &self,
        id: Option<String>,
        scope: SessionScope,
    ) -> DmcResult<Option<crate::presets::StoredPreset>> {
        let Some(id) = id else {
            return Ok(None);
        };
        let presets = self.presets.clone();
        crate::blocking::run(move || presets.list()?.resolve(&id, &scope).map(Some)).await
    }

    /// 创建或恢复会话，并补齐先前尚未结账的卡片和调用。
    pub fn open_or_create_session(
        &self,
        scope: &SessionScope,
        session_id: &str,
    ) -> DmcResult<ResumedSession> {
        self.open_with_host(scope, session_id, None)
    }

    /// 打开会话，在首次创建时接收宿主硬件摘要。
    pub(crate) fn open_with_host(
        &self,
        scope: &SessionScope,
        session_id: &str,
        host: Option<&HostSummary>,
    ) -> DmcResult<ResumedSession> {
        self.open_with_host_and_inspection(scope, session_id, host, None)
    }

    fn open_with_host_and_inspection(
        &self,
        scope: &SessionScope,
        session_id: &str,
        host: Option<&HostSummary>,
        precomputed: Option<DmcResult<InspectionReport>>,
    ) -> DmcResult<ResumedSession> {
        let path = self.check_session_path(scope, session_id)?;
        match self.resume_at(&path, scope, session_id) {
            Ok(resumed) => {
                self.register_session_scope(scope, session_id)?;
                Ok(resumed)
            }
            Err(error) if error.code == ErrorCode::NotFound => {
                let snapshot = crate::plugins::freeze_mcp_snapshot(&self.core)?;
                let tools = self.pinned_tools(&snapshot);
                let prompt = self.build_initial_prompt(tools, scope, host, precomputed)?;
                let mut diary = crate::diary::create_diary_atomically(
                    self.core.paths()?,
                    session_id,
                    scope.clone(),
                    self.core.redactor(),
                    Some(snapshot),
                    Some(prompt.frozen_context().clone()),
                )?;
                let events = diary_resume::read_session(diary.path())?;
                diary.consume_through(diary.offsets().1);
                self.register_session_scope(scope, session_id)?;
                Ok(ResumedSession {
                    diary,
                    events,
                    compaction_index: None,
                })
            }
            Err(error) => Err(error),
        }
    }

    /// 在线程池中登记作用域并打开会话；新建实例会话时先走 `MetaCache` 异步预取体检报告避免重复扫盘。
    pub(crate) async fn open_with_host_async(
        &self,
        scope: &SessionScope,
        session_id: &str,
        host: Option<&HostSummary>,
    ) -> DmcResult<ResumedSession> {
        let wb = self.clone();
        let (sc, id) = (scope.clone(), session_id.to_owned());
        match crate::blocking::run(move || wb.resume_session(&sc, &id)).await {
            Ok(resumed) => Ok(resumed),
            Err(err) if err.code == ErrorCode::NotFound => {
                let precomputed = match scope {
                    SessionScope::Instance { instance_id } => {
                        Some(self.core.inspect_instance_mods(instance_id).await)
                    }
                    SessionScope::Global => None,
                };
                let wb = self.clone();
                let (sc, id, host) = (scope.clone(), session_id.to_owned(), host.cloned());
                crate::blocking::run(move || {
                    wb.open_with_host_and_inspection(&sc, &id, host.as_ref(), precomputed)
                })
                .await
            }
            Err(err) => Err(err),
        }
    }

    /// 打开已有会话，补齐悬空调用，保留历史日志。
    pub fn open_session(
        &self,
        scope: &SessionScope,
        session_id: &str,
    ) -> DmcResult<ResumedSession> {
        self.resume_session(scope, session_id)
    }

    /// 按作用域恢复已有会话并补写中断结果；仅在打开与封面校验成功后才持久化作用域登记。
    pub fn resume_session(
        &self,
        scope: &SessionScope,
        session_id: &str,
    ) -> DmcResult<ResumedSession> {
        let path = self.check_session_path(scope, session_id)?;
        let resumed = self.resume_at(&path, scope, session_id)?;
        self.register_session_scope(scope, session_id)?;
        Ok(resumed)
    }

    /// 从已存在的序号分叉，复制所引用的产物并闭合悬空调用。
    pub async fn fork_session(
        &self,
        scope: &SessionScope,
        session_id: &str,
        from_seq: u64,
        new_session_id: &str,
    ) -> DmcResult<ResumedSession> {
        let workbench = self.clone();
        let (scope, session_id, new_session_id) = (
            scope.clone(),
            session_id.to_owned(),
            new_session_id.to_owned(),
        );
        crate::blocking::run(move || {
            workbench.fork_with_artifacts(&scope, &session_id, from_seq, &new_session_id)
        })
        .await
    }

    fn fork_with_artifacts(
        &self,
        scope: &SessionScope,
        session_id: &str,
        from_seq: u64,
        new_session_id: &str,
    ) -> DmcResult<ResumedSession> {
        let source = self.check_session_path(scope, session_id)?;
        self.check_session_path(scope, new_session_id)?;
        self.validate_meta(&source, scope, session_id)?;
        let diary = diary_resume::fork_session_with_tools(
            &source,
            from_seq,
            new_session_id,
            self.core.paths()?,
            self.core.redactor(),
            || crate::plugins::freeze_mcp_snapshot(&self.core),
        )?;
        drop(diary);
        self.resume_session(scope, new_session_id)
    }

    /// 验证会话登记、作用域及落盘封面，允许活跃会话内只读回取产物。
    pub(crate) fn validate_registered_session(&self, session_id: &str) -> DmcResult<()> {
        validate_id(session_id)?;
        let key = format!("ai_session_scope:{session_id}");
        let owner =
            self.core.db()?.get(&key)?.ok_or_else(|| {
                DmcError::sandbox_violation("读取产物需要绑定到已登记的桌面会话。")
            })?;
        let scope = serde_json::from_str(&owner)?;
        let path = session_path(self.core.paths()?, &scope, session_id)?;
        self.validate_meta(&path, &scope, session_id)
    }

    /// 只读校验会话路径、删除锁与已有作用域归属，绝不在打开/分叉成功前写入 SQLite。
    fn check_session_path(&self, scope: &SessionScope, id: &str) -> DmcResult<PathBuf> {
        let path = session_path(self.core.paths()?, scope, id)?;
        let _guard = SESSION_SCOPE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let db = self.core.db()?;
        if db.get(&format!("ai_session_deleting:{id}"))?.is_some() {
            return Err(DmcError::instance_busy(
                "该会话正在清理删除中，请完成删除后再试。",
            ));
        }
        let key = format!("ai_session_scope:{id}");
        let owner = serde_json::to_string(scope)?;
        if let Some(existing) = db.get(&key)? {
            if existing != owner {
                return Err(DmcError::sandbox_violation("会话 ID 已归属另一作用域"));
            }
        }
        Ok(path)
    }

    /// 在会话文件已真实创建或通过封面校验后，原子登记其可信作用域。
    fn register_session_scope(&self, scope: &SessionScope, id: &str) -> DmcResult<()> {
        let _guard = SESSION_SCOPE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let db = self.core.db()?;
        if db.get(&format!("ai_session_deleting:{id}"))?.is_some() {
            return Err(DmcError::instance_busy(
                "该会话正在清理删除中，请完成删除后再试。",
            ));
        }
        let key = format!("ai_session_scope:{id}");
        let owner = serde_json::to_string(scope)?;
        match db.get(&key)? {
            Some(existing) if existing != owner => {
                return Err(DmcError::sandbox_violation("会话 ID 已归属另一作用域"));
            }
            None => db.set_with_ttl(&key, &owner, None)?,
            _ => {}
        }
        Ok(())
    }

    fn validate_meta(&self, path: &Path, scope: &SessionScope, id: &str) -> DmcResult<()> {
        let event = diary_resume::read_session_meta(path)?;
        check_session_meta(&event, scope, id)
    }

    fn resume_at(&self, path: &Path, scope: &SessionScope, id: &str) -> DmcResult<ResumedSession> {
        diary_resume::resume_session_checked(path, self.core.redactor(), |event| {
            check_session_meta(event, scope, id)
        })
    }
}

fn check_session_meta(event: &DiaryEvent, scope: &SessionScope, id: &str) -> DmcResult<()> {
    if matches!(event, DiaryEvent::SessionMeta { scope: actual, session_id, .. }
            if actual == scope && session_id == id)
    {
        Ok(())
    } else {
        Err(DmcError::sandbox_violation("会话封面与可信作用域不符"))
    }
}
