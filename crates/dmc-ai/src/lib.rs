//! DeepMinecraft 内置 AI 创作与排错工作台（`dmc-ai`，M3 里程碑交付）。
//!
//! 严格单向依赖 `dmc-core`（守住 INV-01 / INV-02），不污染纯核心启动器包；
//! M3 将在此落地只追加 JSONL 日记本、`BTreeMap` 冻结工具表、`ReasoningReplayPolicy`、
//! `artifact.read` 大产物分页回读、闭合边界压缩与 60 轮软熔断。

use std::sync::Arc;

use dmc_core::AppCore;

/// 内置 AI 工作台门面骨架（M3 补全会话循环、工具调度与隔离副本自愈闭环）。
#[derive(Debug, Clone)]
pub struct AiWorkbench {
    core: Arc<AppCore>,
}

impl AiWorkbench {
    /// 绑定底层 `AppCore` 实例创建 AI 工作台门面。
    pub fn new(core: Arc<AppCore>) -> Self {
        Self { core }
    }

    /// 获取底层 `AppCore` 共享句柄（用于通过核心能力读写实例与调度任务）。
    pub fn core(&self) -> &Arc<AppCore> {
        &self.core
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn workbench_wraps_app_core() {
        let core = Arc::new(AppCore::with_defaults());
        let workbench = AiWorkbench::new(Arc::clone(&core));
        let cfg = workbench.core().config_snapshot().await;
        assert_eq!(cfg.schema_version, 1);
    }
}
