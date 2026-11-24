use std::collections::BTreeMap;
use std::sync::Arc;

use tokio::sync::RwLock;

use crate::events::{AppCapabilitiesEvent, EventBus, UiSlotItem, TOPIC_APP_CAPABILITIES};
use crate::types::AppConfig;

/// Central strongly-typed facade of `dmc-core` (zero AI dependencies, INV-01).
///
/// Parallel M1/M2 modules (`storage`, `security`, `net`, `auth`, `java`, `mc`, `content`)
/// attach their concrete services here as each track lands.
#[derive(Debug, Clone)]
pub struct AppCore {
    config: Arc<RwLock<AppConfig>>,
    events: EventBus,
}

impl AppCore {
    pub fn new(config: AppConfig) -> Self {
        Self {
            config: Arc::new(RwLock::new(config)),
            events: EventBus::default(),
        }
    }

    pub fn with_defaults() -> Self {
        Self::new(AppConfig::default())
    }

    pub fn events(&self) -> &EventBus {
        &self.events
    }

    pub async fn config_snapshot(&self) -> AppConfig {
        self.config.read().await.clone()
    }

    pub async fn replace_config(&self, next: AppConfig) {
        let caps = Self::build_capabilities(&next);
        {
            let mut guard = self.config.write().await;
            *guard = next;
        }
        self.events.publish_typed(TOPIC_APP_CAPABILITIES, &caps);
    }

    pub async fn capabilities_snapshot(&self) -> AppCapabilitiesEvent {
        let cfg = self.config.read().await;
        Self::build_capabilities(&cfg)
    }

    fn build_capabilities(cfg: &AppConfig) -> AppCapabilitiesEvent {
        let mut features = BTreeMap::new();
        features.insert("ai_workbench".to_string(), cfg.ai_enabled);
        features.insert("bmclapi_mirror".to_string(), cfg.mirrors.bmclapi.enabled);
        features.insert("mojang_mirror".to_string(), cfg.mirrors.mojang.enabled);
        features.insert("doh".to_string(), cfg.network.doh_enabled);

        let mut ui_slots = Vec::new();
        if cfg.ai_enabled {
            ui_slots.push(UiSlotItem {
                slot: "topbar.right".to_string(),
                widget_id: "ai.drawer_toggle".to_string(),
                order: 10,
            });
        }

        AppCapabilitiesEvent { features, ui_slots }
    }
}
