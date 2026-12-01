//! Strict desktop preset mutations, including revision-bound built-in enablement.

use super::{schema_entry, EmptyAiParams};
use crate::presets::Preset;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(untagged, deny_unknown_fields)]
pub enum AiPresetsUpsertParams {
    Custom {
        expected_revision: u64,
        preset: Preset,
    },
    Builtin {
        expected_revision: u64,
        id: String,
        enabled: bool,
    },
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AiPresetsDeleteParams {
    pub expected_revision: u64,
    pub id: String,
}

pub(super) fn schema_entries() -> [(&'static str, Value); 3] {
    [
        (
            "ai.presets_list",
            schema_entry::<EmptyAiParams>(
                "ai.presets_list",
                "列出内置与玩家预设及当前修订",
                "safe",
            ),
        ),
        (
            "ai.presets_upsert",
            schema_entry::<AiPresetsUpsertParams>(
                "ai.presets_upsert",
                "按修订保存玩家预设或启停内置预设",
                "safe",
            ),
        ),
        (
            "ai.presets_delete",
            schema_entry::<AiPresetsDeleteParams>(
                "ai.presets_delete",
                "按修订删除玩家预设",
                "safe",
            ),
        ),
    ]
}
