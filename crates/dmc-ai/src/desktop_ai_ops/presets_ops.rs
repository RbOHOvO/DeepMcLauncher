//! Desktop-only preset queries and optimistic registry updates.

use crate::desktop_bridge::DesktopBridge;
use crate::desktop_schema::{AiPresetsDeleteParams, AiPresetsUpsertParams};
use dmc_core::DmcResult;
use serde_json::Value;

pub(super) async fn list(bridge: &DesktopBridge) -> DmcResult<Value> {
    let presets = bridge.workbench.presets.clone();
    crate::blocking::run(move || Ok(serde_json::to_value(presets.list()?.as_ref())?)).await
}

pub(super) async fn upsert(
    bridge: &DesktopBridge,
    params: AiPresetsUpsertParams,
) -> DmcResult<Value> {
    let presets = bridge.workbench.presets.clone();
    crate::blocking::run(move || Ok(serde_json::to_value(presets.upsert(params)?)?)).await
}

pub(super) async fn delete(
    bridge: &DesktopBridge,
    params: AiPresetsDeleteParams,
) -> DmcResult<Value> {
    let presets = bridge.workbench.presets.clone();
    crate::blocking::run(move || Ok(serde_json::to_value(presets.delete(params)?)?)).await
}
