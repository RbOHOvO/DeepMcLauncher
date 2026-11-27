/** 全应用统一的响应式内存共享缓存：跨页同步、在途去重、零闪刷新与按前缀精确失效。 */
import { useCallback, useEffect, useRef, useState, useSyncExternalStore } from "react";
import { dmcCall, toDmcError } from "@/api/dmc";

export const DEFAULT_TTL_MS = 5 * 60_000;
export const STATIC_TTL_MS = 24 * 60 * 60_000;
const MAX_ENTRIES = 260;

interface CacheEntry {
  data: unknown;
  at: number;
  ttlMs: number;
}

interface ActiveLoader {
  loader: () => Promise<unknown>;
  ttlMs: number;
}

const entries = new Map<string, CacheEntry>();
const inflight = new Map<string, Promise<unknown>>();
const listeners = new Map<string, Set<() => void>>();
const activeLoaders = new Map<string, ActiveLoader>();
const versions = new Map<string, number>();

function bump(key: string) {
  versions.set(key, (versions.get(key) ?? 0) + 1);
  const subs = listeners.get(key);
  if (!subs) return;
  for (const fn of subs) fn();
}

function normalize(value: unknown): unknown {
  if (Array.isArray(value)) return value.map(normalize);
  if (value && typeof value === "object") {
    const out: Record<string, unknown> = {};
    for (const k of Object.keys(value as Record<string, unknown>).sort()) {
      const v = (value as Record<string, unknown>)[k];
      if (v !== undefined) out[k] = normalize(v);
    }
    return out;
  }
  return value;
}

/** 构造规范化的命令缓存键（参数键排序并剔除 undefined，确保任意调用点生成同一键）。 */
export function cmdKey(command: string, params?: Record<string, unknown>): string {
  if (!params || Object.keys(params).length === 0) return `${command}:`;
  return `${command}:${JSON.stringify(normalize(params))}`;
}

export const modListKey = (instanceId: string) => cmdKey("mod.list", { instance_id: instanceId });
export const modUpdatesKey = (instanceId: string) => cmdKey("mod.plan_updates", { instance_id: instanceId });
export const savesListKey = (instanceId: string) => cmdKey("saves.list", { instance_id: instanceId });
export const shotsListKey = (instanceId: string) => `shots.list:${instanceId}`;
export const snapshotListKey = (instanceId: string) => cmdKey("snapshot.list", { instance_id: instanceId });
export const diskSpaceKey = () => cmdKey("system.disk_space");
export const trashListKey = () => cmdKey("trash.list");
export const aiProfilesKey = () => cmdKey("ai.profile_list");
export const yggPresetsKey = () => cmdKey("auth.yggdrasil_presets");

function isFresh(entry: CacheEntry, ttlOverride?: number): boolean {
  if (entry.at <= 0) return false;
  const ttl = ttlOverride ?? entry.ttlMs;
  return Date.now() - entry.at < ttl;
}

/** 读取未过期的缓存数据；若已过期或不存在返回 undefined。 */
export function getCached<T>(key: string, ttlMs?: number): T | undefined {
  const hit = entries.get(key);
  if (!hit || !isFresh(hit, ttlMs)) return undefined;
  return hit.data as T;
}

/** 读取任意已落库数据（含待静默刷新的旧值），用于切换筛选/刷新的零闪烁保留。 */
export function peekCached<T>(key: string): T | undefined {
  const hit = entries.get(key);
  return hit ? (hit.data as T) : undefined;
}

/** 主动写入缓存并立即同步通知所有订阅了该键的页面与组件。 */
export function setCached<T>(key: string, data: T, ttlMs = DEFAULT_TTL_MS): void {
  if (entries.has(key)) entries.delete(key);
  entries.set(key, { data, at: Date.now(), ttlMs });
  if (entries.size > MAX_ENTRIES) {
    const oldest = entries.keys().next().value;
    if (oldest !== undefined) entries.delete(oldest);
  }
  bump(key);
}

/** 带在途并发去重与共享写回的统一异步读取；未过期命中 0ms 返回，在途并发复用同一 IPC。 */
export function fetchCached<T>(
  key: string,
  loader: () => Promise<T>,
  options?: { ttlMs?: number; force?: boolean },
): Promise<T> {
  const ttlMs = options?.ttlMs ?? DEFAULT_TTL_MS;
  const force = options?.force ?? false;
  if (!force) {
    const fresh = getCached<T>(key, ttlMs);
    if (fresh !== undefined) return Promise.resolve(fresh);
    const pending = inflight.get(key);
    if (pending) return pending as Promise<T>;
  }
  const req = loader().then((data) => {
    setCached(key, data, ttlMs);
    return data;
  }).finally(() => {
    if (inflight.get(key) === req) inflight.delete(key);
  });
  inflight.set(key, req);
  return req;
}

/** 静默预热指定键值，不抛异常；已有缓存或在途请求时自动跳过。 */
export function prefetchCached<T>(
  key: string,
  loader: () => Promise<T>,
  ttlMs = DEFAULT_TTL_MS,
): Promise<T | undefined> {
  const fresh = getCached<T>(key, ttlMs);
  if (fresh !== undefined) return Promise.resolve(fresh);
  return fetchCached(key, loader, { ttlMs }).catch(() => undefined);
}

/** 静默预热只读命令查询（与 useCommandQuery 共享同一规范键与在途去重）。 */
export function prefetchCommand<T>(
  command: string,
  params?: Record<string, unknown>,
  ttlMs = DEFAULT_TTL_MS,
): Promise<T | undefined> {
  const key = cmdKey(command, params);
  return prefetchCached(key, () => dmcCall<T>(command, params), ttlMs);
}

/** 按前缀失效缓存：无活跃订阅的键直接清理，有挂载订阅的键保留旧值平滑显示并触发一次共享后台同步。 */
export function invalidatePrefix(prefix: string, refetchActive = true): void {
  const toRefetch: string[] = [];
  for (const [key, entry] of entries) {
    if (!key.startsWith(prefix)) continue;
    const hasSubs = (listeners.get(key)?.size ?? 0) > 0;
    if (hasSubs) {
      entry.at = 0;
      if (refetchActive) toRefetch.push(key);
    } else {
      entries.delete(key);
    }
  }
  if (refetchActive) {
    for (const key of listeners.keys()) {
      if (key.startsWith(prefix) && (listeners.get(key)?.size ?? 0) > 0 && !toRefetch.includes(key)) {
        toRefetch.push(key);
      }
    }
  }
  for (const key of toRefetch) {
    const active = activeLoaders.get(key);
    if (active) {
      void fetchCached(key, active.loader, { ttlMs: active.ttlMs, force: true }).catch(() => undefined);
    } else {
      bump(key);
    }
  }
}

/** 模组或快照变更后的跨页联动失效（同步首页模组数、版本资源页、快照页与设置存储/回收区）。 */
export function syncAfterInstanceMutation(
  instanceId: string,
  options?: { mods?: boolean; snapshots?: boolean; saves?: boolean; shots?: boolean; trash?: boolean },
): void {
  if (options?.mods) {
    invalidatePrefix(modListKey(instanceId));
  }
  if (options?.snapshots) invalidatePrefix(snapshotListKey(instanceId));
  if (options?.saves) invalidatePrefix(savesListKey(instanceId));
  if (options?.shots) invalidatePrefix(shotsListKey(instanceId));
  if (options?.trash) {
    invalidatePrefix(trashListKey());
    invalidatePrefix(diskSpaceKey());
  }
}

export interface CachedQueryOptions<T> {
  ttlMs?: number;
  debounceMs?: number;
  keepPrevious?: boolean;
  forceLoader?: () => Promise<T>;
  formatError?: (failure: unknown) => string;
}

function defaultFormatError(failure: unknown): string {
  const err = toDmcError(failure);
  return [err.message, err.hint].filter(Boolean).join(" ");
}

/** 响应式只读查询 Hook：命中共享缓存 0ms 返回不重复加载，任一处写回或刷新即刻跨页同步。 */
export function useCachedQuery<T>(
  key: string | null,
  loader: () => Promise<T>,
  options?: CachedQueryOptions<T>,
) {
  const ttlMs = options?.ttlMs ?? DEFAULT_TTL_MS;
  const debounceMs = options?.debounceMs ?? 0;
  const keepPrevious = options?.keepPrevious ?? false;
  const formatError = options?.formatError ?? defaultFormatError;
  const loaderRef = useRef(loader);
  loaderRef.current = loader;
  const forceLoaderRef = useRef(options?.forceLoader);
  forceLoaderRef.current = options?.forceLoader;
  const formatErrorRef = useRef(formatError);
  formatErrorRef.current = formatError;

  const subscribe = useCallback((onChange: () => void) => {
    if (!key) return () => {};
    let set = listeners.get(key);
    if (!set) { set = new Set(); listeners.set(key, set); }
    set.add(onChange);
    return () => {
      set?.delete(onChange);
      if (set && set.size === 0) {
        listeners.delete(key);
        activeLoaders.delete(key);
      }
    };
  }, [key]);

  useSyncExternalStore(subscribe, () => (key ? (versions.get(key) ?? 0) : 0));

  const [errState, setErrState] = useState<{ key: string; message: string }>();
  const [fetchingKey, setFetchingKey] = useState<string | null>(null);
  const lastGood = useRef<T | undefined>(undefined);

  const freshData = key ? getCached<T>(key, ttlMs) : undefined;
  const staleData = key ? peekCached<T>(key) : undefined;
  const currentData = freshData !== undefined ? freshData : staleData;

  useEffect(() => {
    if (!key) return;
    activeLoaders.set(key, { loader: () => loaderRef.current(), ttlMs });
    if (getCached<T>(key, ttlMs) !== undefined) {
      setFetchingKey((prev) => (prev === key ? null : prev));
      return;
    }
    let alive = true;
    const run = () => {
      setFetchingKey(key);
      void fetchCached(key, () => loaderRef.current(), { ttlMs }).then(
        () => {
          if (!alive) return;
          setErrState((prev) => (prev?.key === key ? undefined : prev));
          setFetchingKey((prev) => (prev === key ? null : prev));
        },
        (failure: unknown) => {
          if (!alive) return;
          setErrState({ key, message: formatErrorRef.current(failure) });
          setFetchingKey((prev) => (prev === key ? null : prev));
        },
      );
    };
    if (debounceMs > 0) {
      const timer = window.setTimeout(run, debounceMs);
      return () => { alive = false; window.clearTimeout(timer); };
    }
    run();
    return () => { alive = false; };
  }, [key, ttlMs, debounceMs, freshData === undefined]);

  if (currentData !== undefined) lastGood.current = currentData;
  const data = currentData !== undefined ? currentData : (keepPrevious ? lastGood.current : undefined);
  const error = key && errState?.key === key && freshData === undefined ? errState.message : undefined;
  const fetching = Boolean(key && (fetchingKey === key || inflight.has(key)) && freshData === undefined);
  const loading = fetching && data === undefined;

  const retry = useCallback(() => {
    if (!key) return;
    setErrState((prev) => (prev?.key === key ? undefined : prev));
    setFetchingKey(key);
    const fn = forceLoaderRef.current ?? loaderRef.current;
    void fetchCached(key, fn, { ttlMs, force: true }).then(
      () => { setFetchingKey((prev) => (prev === key ? null : prev)); },
      (failure: unknown) => {
        setErrState({ key, message: formatErrorRef.current(failure) });
        setFetchingKey((prev) => (prev === key ? null : prev));
      },
    );
  }, [key, ttlMs]);

  return { data, error, loading, fetching, retry };
}
