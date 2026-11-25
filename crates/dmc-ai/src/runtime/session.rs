//! 验证会话作用域、保持开聊快照并开启或闭合日记。

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use dmc_core::security::resolve_in_sandbox;
use dmc_core::{DmcError, DmcResult, ErrorCode, SandboxAccessMode};

use super::AiWorkbench;
use crate::diary::{session_path, DiaryEvent, SessionDiary, SessionScope};
use crate::diary_resume::{self, ResumedSession};
use crate::prompt::{HostSummary, Prompt};

static SESSION_SCOPE_LOCK: Mutex<()> = Mutex::new(());

impl AiWorkbench {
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
        let path = self.session_path(scope, session_id)?;
        match self.resume_at(&path, scope, session_id) {
            Err(error) if error.code == ErrorCode::NotFound => {
                let mut diary = SessionDiary::create(
                    self.core.paths()?,
                    session_id,
                    scope.clone(),
                    self.core.redactor(),
                )?;
                self.freeze_prompt(scope, host, &mut diary, &[])?;
                let events = diary_resume::read_session(diary.path())?;
                Ok(ResumedSession {
                    diary,
                    events,
                    compaction_index: None,
                })
            }
            result => result,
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

    /// 按作用域恢复已有会话并补写中断结果。
    pub fn resume_session(
        &self,
        scope: &SessionScope,
        session_id: &str,
    ) -> DmcResult<ResumedSession> {
        self.resume_at(&self.session_path(scope, session_id)?, scope, session_id)
    }

    /// 从已存在的序号分叉，再闭合新分支上的悬空调用。
    pub fn fork_session(
        &self,
        scope: &SessionScope,
        session_id: &str,
        from_seq: u64,
        new_session_id: &str,
    ) -> DmcResult<ResumedSession> {
        let source = self.session_path(scope, session_id)?;
        let _ = self.session_path(scope, new_session_id)?;
        self.validate_meta(&source, scope, session_id)?;
        let diary = diary_resume::fork_session(
            &source,
            from_seq,
            new_session_id,
            self.core.paths()?,
            self.core.redactor(),
        )?;
        drop(diary);
        self.resume_session(scope, new_session_id)
    }

    /// 保存或恢复日记中的开聊上下文。
    pub(super) fn freeze_prompt(
        &self,
        scope: &SessionScope,
        host: Option<&HostSummary>,
        diary: &mut SessionDiary,
        events: &[DiaryEvent],
    ) -> DmcResult<Prompt> {
        let fallback = HostSummary {
            os: std::env::consts::OS.to_owned(),
            chip: std::env::consts::ARCH.to_owned(),
            memory_mib: 0,
        };
        let host = host.unwrap_or(&fallback);
        let redactor = self.core.redactor();
        if let Some(snapshot) = events.iter().find_map(|event| match event {
            DiaryEvent::SessionContext { snapshot } => Some(snapshot),
            _ => None,
        }) {
            return Ok(Prompt::new(self.tools.clone(), host, None, None, redactor)?
                .with_frozen_context(snapshot.clone()));
        }
        let mut instance = None;
        let mut project = None;
        if let SessionScope::Instance { instance_id } = scope {
            instance = Some(self.core.load_instance(instance_id)?);
            let root = self.core.instance_dir(instance_id)?;
            let rel = ".dmc/PROJECT.md";
            let path = resolve_in_sandbox(&root, rel, SandboxAccessMode::CoreInternal)?;
            if path == root.canonicalize()?.join(rel) {
                use std::io::Read;
                match std::fs::File::open(path) {
                    Ok(file) => {
                        let mut bytes = Vec::new();
                        file.take(32 * 1024).read_to_end(&mut bytes)?;
                        project = Some(String::from_utf8_lossy(&bytes).into_owned());
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                    Err(err) => return Err(err.into()),
                }
            }
        }
        let prompt = Prompt::new(
            self.tools.clone(),
            host,
            instance.as_ref(),
            project.as_deref(),
            redactor,
        )?;
        diary.append(&DiaryEvent::SessionContext {
            snapshot: prompt.frozen_context().clone(),
        })?;
        Ok(prompt)
    }

    fn session_path(&self, scope: &SessionScope, id: &str) -> DmcResult<PathBuf> {
        let path = session_path(self.core.paths()?, scope, id)?;
        let _guard = SESSION_SCOPE_LOCK
            .lock()
            .map_err(|_| DmcError::internal("会话登记锁异常"))?;
        let db = self.core.db()?;
        let key = format!("ai_session_scope:{id}");
        let owner = serde_json::to_string(scope)?;
        match db.get(&key)? {
            Some(existing) if existing != owner => {
                return Err(DmcError::sandbox_violation("会话 ID 已归属另一作用域"));
            }
            None => db.set_with_ttl(&key, &owner, None)?,
            _ => {}
        }
        Ok(path)
    }

    fn validate_meta(&self, path: &Path, scope: &SessionScope, id: &str) -> DmcResult<()> {
        let events = diary_resume::read_session(path)?;
        if matches!(events.first(), Some(DiaryEvent::SessionMeta { scope: actual, session_id, .. })
                if actual == scope && session_id == id)
        {
            Ok(())
        } else {
            Err(DmcError::sandbox_violation("会话封面与可信作用域不符"))
        }
    }

    fn resume_at(&self, path: &Path, scope: &SessionScope, id: &str) -> DmcResult<ResumedSession> {
        self.validate_meta(path, scope, id)?;
        diary_resume::resume_session(path, self.core.redactor())
    }
}
