/** 按版本持久化的「忽略前置提示」状态：支持可选/误报前置一键静音，并实时同步首页、资源页与助手状态条。 */
import { useSyncExternalStore } from "react";
import type { InspectionAnomaly } from "@/api/types";

const STORAGE_KEY = "dmc.ignored-deps.v1";
const EMPTY: readonly string[] = Object.freeze([]);

type IgnoredMap = Record<string, string[]>;

let cache: IgnoredMap | null = null;
const listeners = new Set<() => void>();

export function normalizeDepId(id: string): string {
  return id.trim().toLowerCase().replace(/-/g, "_");
}

function readStore(): IgnoredMap {
  if (cache) return cache;
  try {
    const raw = localStorage.getItem(STORAGE_KEY);
    if (!raw) { cache = {}; return cache; }
    const parsed = JSON.parse(raw);
    if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) {
      const clean: IgnoredMap = {};
      for (const [k, v] of Object.entries(parsed)) {
        if (Array.isArray(v)) {
          clean[k] = v.filter((x): x is string => typeof x === "string" && x.trim().length > 0);
        }
      }
      cache = clean;
      return cache;
    }
  } catch { /* 忽略损坏的本地缓存 */ }
  cache = {};
  return cache;
}

function writeStore(next: IgnoredMap) {
  cache = next;
  try {
    localStorage.setItem(STORAGE_KEY, JSON.stringify(next));
  } catch { /* 忽略隐私模式写入限制 */ }
  for (const listener of listeners) listener();
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => { listeners.delete(listener); };
}

export function getIgnoredDeps(instanceId?: string): readonly string[] {
  if (!instanceId) return EMPTY;
  return readStore()[instanceId] ?? EMPTY;
}

export function useIgnoredDeps(instanceId?: string): readonly string[] {
  return useSyncExternalStore(
    subscribe,
    () => getIgnoredDeps(instanceId),
    () => EMPTY,
  );
}

export function isDepIgnored(ignoredIds: readonly string[], modId: string): boolean {
  if (ignoredIds.length === 0) return false;
  const target = normalizeDepId(modId);
  return ignoredIds.some((id) => normalizeDepId(id) === target);
}

export function ignoreDep(instanceId: string, modId: string): void {
  const store = readStore();
  const prev = store[instanceId] ?? [];
  if (isDepIgnored(prev, modId)) return;
  writeStore({ ...store, [instanceId]: [...prev, modId] });
}

export function restoreIgnoredDep(instanceId: string, modId: string): void {
  const store = readStore();
  const prev = store[instanceId] ?? [];
  const target = normalizeDepId(modId);
  const nextList = prev.filter((id) => normalizeDepId(id) !== target);
  if (nextList.length === prev.length) return;
  const next = { ...store };
  if (nextList.length === 0) delete next[instanceId];
  else next[instanceId] = nextList;
  writeStore(next);
}

export function clearIgnoredDeps(instanceId: string): void {
  const store = readStore();
  if (!(instanceId in store)) return;
  const next = { ...store };
  delete next[instanceId];
  writeStore(next);
}

/** 计算排除用户主动忽略的缺失前置后的有效异常数量。 */
export function countActiveAnomalies(
  anomalies: readonly InspectionAnomaly[] | undefined,
  ignoredIds: readonly string[],
  fallbackErrorCount?: number,
): number {
  if (!Array.isArray(anomalies)) return fallbackErrorCount ?? 0;
  if (ignoredIds.length === 0) return anomalies.length;
  return anomalies.filter((item) => {
    if (item.kind === "MISSING_DEPENDENCY" && !item.is_virtual_env) {
      return !isDepIgnored(ignoredIds, item.target_mod_id);
    }
    return true;
  }).length;
}

/** 体检尚未返回异常列表时保留未知状态。 */
export function countActiveAnomaliesOrNull(
  anomalies: readonly InspectionAnomaly[] | undefined,
  ignoredIds: readonly string[],
): number | null {
  return anomalies === undefined ? null : countActiveAnomalies(anomalies, ignoredIds);
}
