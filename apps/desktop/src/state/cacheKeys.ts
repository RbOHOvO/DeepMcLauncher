/** 为命令查询、版本资源与助手会话生成稳定的共享缓存键。 */
import type { SessionScope } from "@/pages/assistant/sessionTypes";

function normalizeParams(value: unknown): unknown {
  if (Array.isArray(value)) return value.map(normalizeParams);
  if (value && typeof value === "object") {
    const record = value as Record<string, unknown>;
    const sorted: Record<string, unknown> = {};
    for (const key of Object.keys(record).sort()) {
      const field = record[key];
      if (field !== undefined) sorted[key] = normalizeParams(field);
    }
    return sorted;
  }
  return value;
}

/** 构造规范化的命令缓存键（参数键排序并剔除 undefined，确保任意调用点生成同一键）。 */
export function cmdKey(command: string, params?: Record<string, unknown>): string {
  if (!params) return `${command}:`;
  const keys = Object.keys(params);
  if (!keys.length) return `${command}:`;
  // 高频查询通常只有一个版本 ID；顺序已规范的标量参数可直接序列化。
  if (!("toJSON" in params) && keys.every((key) =>
    key !== "__proto__" && (params[key] === null || typeof params[key] !== "object"))) {
    if (keys.every((key, i) => !i || keys[i - 1] <= key)) return `${command}:${JSON.stringify(params)}`;
    // JSON 会优先枚举整数键；存在数字开头的键时，走对象规范化以保持旧缓存键兼容。
    if (!keys.some((key) => /^\d/.test(key))) return `${command}:${JSON.stringify(params, keys.sort())}`;
  }
  return `${command}:${JSON.stringify(normalizeParams(params))}`;
}

export const modListKey = (instanceId: string) => cmdKey("mod.list", { instance_id: instanceId });
export const modUpdatesKey = (instanceId: string) => cmdKey("mod.plan_updates", { instance_id: instanceId });
export const modMissingDepsPrefix = (instanceId: string) => `mod.plan_missing_deps:${instanceId}:`;
export const modMissingDepsKey = (instanceId: string, signature: string) =>
  `${modMissingDepsPrefix(instanceId)}${signature}`;
export const savesListKey = (instanceId: string) => cmdKey("saves.list", { instance_id: instanceId });
export const shotsListKey = (instanceId: string) => `shots.list:${instanceId}`;
export const shotDataUrlKey = (instanceId: string, fileName: string) => `shots.data_url:${instanceId}/${fileName}`;
export const snapshotListKey = (instanceId: string) => cmdKey("snapshot.list", { instance_id: instanceId });
export const preflightKey = (instanceId: string) => cmdKey("mc.preflight", { instance_id: instanceId });
export const jarInspectKey = (instanceId: string) => cmdKey("jar.inspect", { instance_id: instanceId });
export const workspaceListKey = (instanceId: string, relPath: string) => `workspace.list:${instanceId}:${relPath}`;
export const workspaceReadKey = (instanceId: string, relPath: string) => `workspace.read:${instanceId}:${relPath}`;
export const logReadKey = (instanceId: string, runId: string) => `log.read:${instanceId}:${runId}`;
export const diskSpaceKey = () => cmdKey("system.disk_space");
export const trashListKey = () => cmdKey("trash.list");
export const curseforgeKeyStatusKey = () => cmdKey("content.curseforge_key_status");
export const aiProfilesKey = () => cmdKey("ai.profile_list");
export const aiProfileModelsKey = (profileId: string | undefined, baseUrl: string) =>
  cmdKey("ai.profile_models", { id: profileId ?? "", base_url: baseUrl.trim() });
export const aiPluginsKey = () => cmdKey("ai.plugins_get");
export const aiSessionsKey = (scope: SessionScope) => cmdKey("ai.session_list", { scope });
export const aiSessionOpenKey = (scope: SessionScope, sessionId: string) =>
  cmdKey("ai.session_open", { scope, session_id: sessionId });
export const aiWorkspaceFilesPrefix = () => "ai.workspace_files:";
export const aiWorkspaceFilesKey = (scope: SessionScope, query = "") =>
  cmdKey("ai.workspace_files", { scope, query });
export const yggPresetsKey = () => cmdKey("auth.yggdrasil_presets");
