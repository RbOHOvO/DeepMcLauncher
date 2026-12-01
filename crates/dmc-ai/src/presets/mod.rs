//! Player-defined, turn-scoped Minecraft workflows and their private registry.

mod builtins;
mod codec;
mod revision;
mod stamp;
pub(crate) use stamp::Stamp as FileStamp;
mod store;
#[cfg(test)]
mod tests;
#[cfg(windows)]
mod windows;

use dmc_core::{DmcError, DmcResult};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::diary::{DiaryEvent, SessionScope};

pub(crate) use store::PresetStore;

/// Session types where a workflow can be activated.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PresetScope {
    #[default]
    All,
    Instance,
    Global,
}

/// Editable fields of a player workflow.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Preset {
    pub id: String,
    pub name: String,
    pub cmd: String,
    pub system_template: String,
    #[serde(default)]
    pub scope: PresetScope,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct StoredPreset {
    #[serde(flatten)]
    pub preset: Preset,
    #[serde(default = "initial_revision")]
    pub template_revision: u64,
}

fn initial_revision() -> u64 {
    1
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct PresetView {
    #[serde(flatten)]
    pub entry: StoredPreset,
    pub builtin: bool,
    pub enabled: bool,
}

#[derive(Serialize)]
pub(crate) struct PresetList {
    pub revision: u64,
    pub presets: Vec<PresetView>,
}

impl PresetList {
    pub fn resolve(&self, id: &str, scope: &SessionScope) -> DmcResult<StoredPreset> {
        let item = self
            .presets
            .iter()
            .find(|v| v.entry.preset.id == id && v.enabled)
            .ok_or_else(|| DmcError::not_found("预设不存在或已停用。"))?;
        match (item.entry.preset.scope, scope) {
            (PresetScope::Instance, SessionScope::Global)
            | (PresetScope::Global, SessionScope::Instance { .. }) => {
                Err(DmcError::invalid_params("当前会话作用域不适用于此预设。"))
            }
            _ => Ok(item.entry.clone()),
        }
    }
}

impl StoredPreset {
    pub fn repair_workflow(&self) -> bool {
        matches!(
            self.preset.id.as_str(),
            "builtin.crash" | "builtin.conflict" | "builtin.bisect"
        )
    }

    pub fn planning_workflow(&self) -> bool {
        matches!(self.preset.id.as_str(), "builtin.pack" | "builtin.migrate")
    }

    pub fn activation(self, turn_id: &str) -> DiaryEvent {
        DiaryEvent::TurnPresetApplied {
            turn_id: turn_id.to_owned(),
            id: self.preset.id,
            template_revision: self.template_revision,
            instruction: self.preset.system_template,
        }
    }
}
