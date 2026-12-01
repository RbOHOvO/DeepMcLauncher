//! 从日记封面恢复一、二层提示；常规对话与手动压缩共用相同的冻结工具目录。

use std::collections::VecDeque;

use dmc_core::content::inspector::InspectionReport;
use dmc_core::DmcResult;

use super::AiWorkbench;
use crate::diary::{DiaryEvent, SessionScope};
use crate::diary_resume::ResumedSession;
use crate::plugins::McpToolSnapshot;
use crate::prompt::{HostSummary, Prompt};
use crate::tools::FrozenTools;

/// 允许交替使用新旧会话。按目录内容命中可以在配置相同的会话间共享，淘汰只影响重新编译成本。
#[derive(Default)]
pub(super) struct RecentToolSets(VecDeque<(McpToolSnapshot, FrozenTools)>);

impl RecentToolSets {
    fn get_or_compile(&mut self, snapshot: &McpToolSnapshot) -> FrozenTools {
        const MAX_ENTRIES: usize = 4;
        let entry = if let Some(index) = self.0.iter().position(|(stored, _)| stored == snapshot) {
            self.0.remove(index).expect("命中位置在当前队列内")
        } else {
            if self.0.len() == MAX_ENTRIES {
                self.0.pop_back();
            }
            (
                snapshot.clone(),
                FrozenTools::build_with_mcp_tools(
                    snapshot.builtin_catalog_version,
                    &snapshot.bindings,
                    None,
                ),
            )
        };
        let tools = entry.1.clone();
        self.0.push_front(entry);
        tools
    }
}

impl AiWorkbench {
    /// 旧封面与空清单共享内置目录。最近使用的扩展清单按内容命中缓存，
    /// 多轮与相同配置的不同会话均可复用编译结果；切换工作负载也不会无限积累 Schema。
    fn session_tools(&self, events: &[DiaryEvent]) -> FrozenTools {
        let Some(DiaryEvent::SessionMeta {
            mcp_tools: Some(snapshot),
            ..
        }) = events.first()
        else {
            return self.tools.clone();
        };
        self.pinned_tools(snapshot)
    }

    pub(super) fn pinned_tools(&self, snapshot: &McpToolSnapshot) -> FrozenTools {
        if snapshot.bindings.is_empty() {
            return FrozenTools::for_version(snapshot.builtin_catalog_version);
        }
        self.frozen_mcp
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_or_compile(snapshot)
    }

    /// 从已有日记的开聊快照只读恢复 `Prompt`，供手动压缩与常规轮次共享前缀。
    pub(crate) fn freeze_prompt_readonly(
        &self,
        scope: &SessionScope,
        events: &[DiaryEvent],
    ) -> DmcResult<Prompt> {
        let tools = self.session_tools(events);
        if let Some(snapshot) = frozen_snapshot(events) {
            return Ok(Prompt::from_frozen(tools, snapshot));
        }
        let fallback = default_host_summary();
        let redactor = self.core.redactor();
        let instance = match scope {
            SessionScope::Instance { instance_id } => Some(self.core.load_instance(instance_id)?),
            SessionScope::Global => None,
        };
        Prompt::new(tools, &fallback, instance.as_ref(), None, redactor)
    }

    /// 供异步轮次准备 `Prompt`：已有开聊快照时零阻塞内存构造，缺失时才转入阻塞池采集并落盘。
    pub(super) async fn freeze_prompt_for_turn_async(
        &self,
        scope: &SessionScope,
        host: Option<&HostSummary>,
        mut session: ResumedSession,
    ) -> DmcResult<(Prompt, ResumedSession)> {
        let tools = self.session_tools(&session.events);
        if let Some(snapshot) = frozen_snapshot(&session.events) {
            let prompt = Prompt::from_frozen(tools, snapshot);
            return Ok((prompt, session));
        }
        let precomputed = match scope {
            SessionScope::Instance { instance_id } => {
                Some(self.core.inspect_instance_mods(instance_id).await)
            }
            SessionScope::Global => None,
        };
        let (wb, scope, host) = (self.clone(), scope.clone(), host.cloned());
        crate::blocking::run(move || {
            let prompt = wb.build_initial_prompt(tools, &scope, host.as_ref(), precomputed)?;
            session.diary.append(&DiaryEvent::SessionContext {
                snapshot: prompt.frozen_context().clone(),
            })?;
            Ok((prompt, session))
        })
        .await
    }

    /// 使用指定的冻结工具表保存或恢复开聊上下文（可选复用预取体检报告）。
    pub(super) fn build_initial_prompt(
        &self,
        tools: FrozenTools,
        scope: &SessionScope,
        host: Option<&HostSummary>,
        precomputed: Option<DmcResult<InspectionReport>>,
    ) -> DmcResult<Prompt> {
        let fallback = default_host_summary();
        let host = host.unwrap_or(&fallback);
        let redactor = self.core.redactor();
        let mut instance = None;
        let mut project = None;
        if let SessionScope::Instance { instance_id } = scope {
            instance = Some(self.core.load_instance(instance_id)?);
            let note = crate::memory_store::read_project_stream(&self.core, instance_id)?;
            project = note.sha256.map(|_| note.content);
        }
        let extra = super::context::collect_scope_context(
            &self.core,
            scope,
            instance.as_ref(),
            redactor,
            precomputed,
        );
        Prompt::new(tools, host, instance.as_ref(), project.as_deref(), redactor)?
            .with_extra_context(extra, redactor)
    }
}

fn default_host_summary() -> HostSummary {
    HostSummary {
        os: std::env::consts::OS.to_owned(),
        chip: std::env::consts::ARCH.to_owned(),
        memory_mib: dmc_core::host_total_memory_mib(),
    }
}

fn frozen_snapshot(events: &[DiaryEvent]) -> Option<&serde_json::Value> {
    events.iter().find_map(|event| match event {
        DiaryEvent::SessionContext { snapshot } => Some(snapshot),
        _ => None,
    })
}
