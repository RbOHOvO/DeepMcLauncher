/** 让编辑器与输入框共享带修订号的提示词预设。 */
import { mcHarness, toDmcError } from "@/api/dmc";
import { cmdKey, fetchCached, invalidatePrefix, setCached, useCachedQuery } from "@/state/dataCache";
import { resolveSlashPreset } from "./slashCommands";
import type { PresetInput, PresetList, SessionScope } from "./sessionTypes";

const key = cmdKey("ai.presets_list");
export const usePresets = () => useCachedQuery(key, mcHarness.listPresets);
export const loadPresets = () => fetchCached(key, mcHarness.listPresets);

export async function presetForMessage(text: string, scope: SessionScope) {
  const match = resolveSlashPreset(text, (await loadPresets()).presets, scope);
  if (match?.error) throw new Error(match.error);
  return match?.presetId ? match : undefined;
}

async function publish(update: Promise<PresetList>) {
  try {
    const catalog = await update;
    setCached(key, catalog);
    return catalog;
  } catch (failure) {
    if (toDmcError(failure).code === "CONFLICT") invalidatePrefix(key);
    throw failure;
  }
}

export function savePreset(expected_revision: number, preset: PresetInput) {
  return publish(mcHarness.upsertPreset({ expected_revision, preset }));
}
export function togglePreset(expected_revision: number, id: string, enabled: boolean) {
  return publish(mcHarness.upsertPreset({ expected_revision, id, enabled }));
}
export function deletePreset(expected_revision: number, id: string) {
  return publish(mcHarness.deletePreset({ expected_revision, id }));
}
