//! DeepMinecraft built-in AI workbench (`dmc-ai`, scheduled for M3).
//!
//! Unidirectionally depends on `dmc-core` (INV-01 / INV-02).

use std::sync::Arc;

use dmc_core::AppCore;

/// Placeholder AI workbench facade wired in M3 (JSONL sessions, `BTreeMap` tool catalog,
/// reasoning replay policy, `artifact.read`, compaction, and 60-turn circuit breaker).
#[derive(Debug, Clone)]
pub struct AiWorkbench {
    core: Arc<AppCore>,
}

impl AiWorkbench {
    pub fn new(core: Arc<AppCore>) -> Self {
        Self { core }
    }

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
