/** 共享查询缓存与 React 订阅，合并并发请求并在数据过期后后台刷新。 */
import { useCallback, useEffect, useRef, useState, useSyncExternalStore } from "react";
import { dmcCall, toDmcError } from "@/api/dmc";
import {
  cmdKey, diskSpaceKey, jarInspectKey, modListKey, modMissingDepsPrefix, modUpdatesKey, preflightKey,
  savesListKey, shotsListKey, snapshotListKey, trashListKey, workspaceListKey,
} from "./cacheKeys";
import {
  clearPersistedCatalogPrefix,
  hydrateCatalogCache,
  isPersistableCatalogKey,
  scheduleCatalogPersist,
  type PersistedCacheEntry,
} from "./cachePersist";

export * from "./cacheKeys";

const DEFAULT_TTL_MS = 5 * 60_000;
export const STATIC_TTL_MS = 24 * 60 * 60_000;
const MAX_ENTRIES = 600;
const MAX_GENERATIONS = 2000;

const entries = hydrateCatalogCache();
const inflight = new Map<string, Promise<unknown>>();
const listeners = new Map<string, Set<() => void>>();
const versions = new Map<string, number>();
const generations = new Map<string, number>();
const pendingRefetch = new Set<string>();
let nextGeneration = 0;

function advanceGeneration(key: string): number {
  const generation = ++nextGeneration;
  generations.delete(key);
  generations.set(key, generation);
  if (generations.size > MAX_GENERATIONS) {
    for (const candidate of generations.keys()) {
      if (generations.size <= MAX_GENERATIONS) break;
      if (!inflight.has(candidate)) generations.delete(candidate);
    }
  }
  return generation;
}

export function cacheGeneration(key: string): number {
  return generations.get(key) ?? 0;
}

function notifySubscribers(key: string) {
  versions.set(key, (versions.get(key) ?? 0) + 1);
  const subscribers = listeners.get(key);
  if (!subscribers) return;
  for (const notify of subscribers) notify();
}

function isFresh(entry: PersistedCacheEntry, ttlOverride?: number): boolean {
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

/** Enrichment can patch the observed entry without superseding a pending reload. */
export function patchCached<T>(key: string, generation: number, observed: T, patch: (data: T) => T): boolean {
  const entry = entries.get(key);
  if (!entry || entry.data !== observed || cacheGeneration(key) !== generation) return false;
  const data = patch(observed);
  if (data !== observed) {
    entries.set(key, { ...entry, data });
    notifySubscribers(key);
  }
  return true;
}

function writeCacheEntry<T>(key: string, data: T, ttlMs: number): void {
  pendingRefetch.delete(key);
  if (entries.has(key)) entries.delete(key);
  entries.set(key, { data, at: Date.now(), ttlMs });
  if (entries.size > MAX_ENTRIES) {
    const oldest = entries.keys().next().value;
    if (oldest !== undefined) entries.delete(oldest);
  }
  if (isPersistableCatalogKey(key)) scheduleCatalogPersist(entries);
  notifySubscribers(key);
}

/** 主动写入缓存（递增请求代次以拦截旧在途慢响应覆写）并立即同步通知订阅者。 */
export function setCached<T>(key: string, data: T, ttlMs = DEFAULT_TTL_MS): void {
  advanceGeneration(key);
  inflight.delete(key);
  writeCacheEntry(key, data, ttlMs);
}

/** 带在途并发去重与代次校验写回的统一异步读取；未过期命中 0ms 返回，拒绝旧代次响应写回。 */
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
  const generation = advanceGeneration(key);
  const request = loader().then((data) => {
    if (cacheGeneration(key) === generation) {
      writeCacheEntry(key, data, ttlMs);
      return data;
    }
    const latest = peekCached<T>(key);
    return latest !== undefined ? latest : data;
  }).finally(() => {
    if (inflight.get(key) === request) inflight.delete(key);
  });
  inflight.set(key, request);
  return request;
}

/** 静默预热指定键值，不抛异常；已有缓存或在途请求时自动跳过。 */
export function prefetchCached<T>(
  key: string,
  loader: () => Promise<T>,
  ttlMs = DEFAULT_TTL_MS,
): Promise<T | undefined> {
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

/** 按前缀失效缓存：递增匹配键代次防旧在途请求回写；refetchActive 为真时由已挂载 useCachedQuery 单次去重重拉。 */
export function invalidatePrefix(prefix: string, refetchActive = true): void {
  const matchedKeys = new Set<string>();
  for (const key of entries.keys()) if (key.startsWith(prefix)) matchedKeys.add(key);
  for (const key of inflight.keys()) if (key.startsWith(prefix)) matchedKeys.add(key);
  for (const key of listeners.keys()) if (key.startsWith(prefix)) matchedKeys.add(key);

  const toNotify: string[] = [];
  for (const key of matchedKeys) {
    const hadInflight = inflight.delete(key);
    advanceGeneration(key);
    const hasSubs = (listeners.get(key)?.size ?? 0) > 0;
    const entry = entries.get(key);
    if (entry) {
      if (hasSubs) entry.at = 0;
      else entries.delete(key);
    }
    if (!hasSubs) {
      pendingRefetch.delete(key);
    } else if (refetchActive || hadInflight) {
      pendingRefetch.add(key);
      toNotify.push(key);
    }
  }
  clearPersistedCatalogPrefix(prefix, entries);
  for (const key of toNotify) notifySubscribers(key);
}

/** 模组、资源包或快照变更后的跨页联动失效（同步首页模组数、助手摘要、版本资源页、快照页与设置存储/回收区）。 */
export function syncAfterInstanceMutation(
  instanceId: string,
  options?: { mods?: boolean; packs?: boolean; snapshots?: boolean; saves?: boolean; shots?: boolean; trash?: boolean },
): void {
  invalidatePrefix(preflightKey(instanceId));
  if (options?.mods) {
    invalidatePrefix(modUpdatesKey(instanceId));
    invalidatePrefix(modListKey(instanceId));
    invalidatePrefix(jarInspectKey(instanceId));
    invalidatePrefix(modMissingDepsPrefix(instanceId));
  }
  if (options?.packs) {
    invalidatePrefix(workspaceListKey(instanceId, "shaderpacks"));
    invalidatePrefix(workspaceListKey(instanceId, "resourcepacks"));
  }
  if (options?.snapshots) invalidatePrefix(snapshotListKey(instanceId));
  if (options?.saves) invalidatePrefix(savesListKey(instanceId));
  if (options?.shots) invalidatePrefix(shotsListKey(instanceId));
  if (options?.trash) {
    invalidatePrefix(trashListKey());
    invalidatePrefix(diskSpaceKey());
  }
}

interface CachedQueryOptions<T> {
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
    const subscribers = listeners.get(key) ?? new Set<() => void>();
    listeners.set(key, subscribers);
    subscribers.add(onChange);
    return () => {
      subscribers.delete(onChange);
      if (subscribers.size === 0) {
        listeners.delete(key);
        pendingRefetch.delete(key);
        if (entries.get(key)?.at === 0) entries.delete(key);
      }
    };
  }, [key]);

  const version = useSyncExternalStore(subscribe, () => (key ? (versions.get(key) ?? 0) : 0));

  const [errState, setErrState] = useState<{ key: string; message: string }>();
  const [fetchingKey, setFetchingKey] = useState<string | null>(null);
  const lastGood = useRef<T | undefined>(undefined);

  const entry = key ? entries.get(key) : undefined;
  const currentData = entry?.data as T | undefined;
  const missingFreshData = currentData === undefined || !entry || !isFresh(entry, ttlMs);

  useEffect(() => {
    if (!key) return;
    if (getCached<T>(key, ttlMs) !== undefined) {
      pendingRefetch.delete(key);
      setErrState((prev) => (prev?.key === key ? undefined : prev));
      setFetchingKey((prev) => (prev === key ? null : prev));
      return;
    }
    let alive = true;
    const run = () => {
      pendingRefetch.delete(key);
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
  }, [key, ttlMs, debounceMs, missingFreshData, version]);

  if (currentData !== undefined) lastGood.current = currentData;
  const data = currentData !== undefined ? currentData : (keepPrevious ? lastGood.current : undefined);
  const error = key && errState?.key === key && missingFreshData ? errState.message : undefined;
  const fetching = Boolean(
    key && (fetchingKey === key || inflight.has(key) || pendingRefetch.has(key)) && missingFreshData,
  );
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
