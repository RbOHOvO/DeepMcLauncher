/** 仅持久化公开只读目录元数据（核心清单、加载器与资源市场）的 SWR 本地缓存层；严禁写入任何凭据、密钥、路径或隐私对话。 */

export interface PersistedCacheEntry {
  data: unknown;
  at: number;
  ttlMs: number;
}

const STORAGE_KEY = "dmc.catalog-cache.v1";
const MAX_PERSISTED_ENTRIES = 120;
const MAX_PERSISTED_AGE_MS = 7 * 24 * 60 * 60_000;
const MAX_STORAGE_CHARS = 2_200_000;

/** 严格白名单：仅允许无敏感信息的公开只读目录键落盘，遵守 INV-04 隐私边界。 */
const PERSISTABLE_PREFIXES: readonly string[] = [
  "mc.list_versions:",
  "mc.list_loader_versions:",
  "content.search:",
  "content.list_versions:",
  "content.get_project:",
  "auth.yggdrasil_presets:",
];

let flushTimer: number | null = null;
let latestSource: Map<string, PersistedCacheEntry> | null = null;

export function isPersistableCatalogKey(key: string): boolean {
  return PERSISTABLE_PREFIXES.some((prefix) => key.startsWith(prefix));
}

function prefixTouchesCatalog(prefix: string): boolean {
  return PERSISTABLE_PREFIXES.some((allowed) => prefix.startsWith(allowed) || allowed.startsWith(prefix));
}

/** 启动时同步水合公开目录缓存，冷启动即可 0ms 呈现上次目录并在后台静默校验更新。 */
export function hydrateCatalogCache(): Map<string, PersistedCacheEntry> {
  const result = new Map<string, PersistedCacheEntry>();
  if (typeof window === "undefined") return result;
  try {
    const raw = window.localStorage.getItem(STORAGE_KEY);
    if (!raw) return result;
    const parsed: unknown = JSON.parse(raw);
    if (!parsed || typeof parsed !== "object" || !Array.isArray((parsed as { items?: unknown }).items)) {
      return result;
    }
    const now = Date.now();
    for (const item of (parsed as { items: unknown[] }).items) {
      if (!Array.isArray(item) || item.length !== 2) continue;
      const [key, entry] = item;
      if (typeof key !== "string" || !isPersistableCatalogKey(key)) continue;
      if (!entry || typeof entry !== "object") continue;
      const rec = entry as Partial<PersistedCacheEntry>;
      if (typeof rec.at !== "number" || typeof rec.ttlMs !== "number" || rec.data === undefined) continue;
      if (rec.at > 0 && now - rec.at > MAX_PERSISTED_AGE_MS) continue;
      result.set(key, { data: rec.data, at: rec.at, ttlMs: rec.ttlMs });
    }
  } catch {
    // 本地存储不可用或数据损坏时静默回退为空，不影响正常拉取。
  }
  return result;
}

function flushNow(): void {
  flushTimer = null;
  if (typeof window === "undefined" || !latestSource) return;
  const collected: [string, PersistedCacheEntry][] = [];
  for (const [key, entry] of latestSource) {
    if (!isPersistableCatalogKey(key) || entry.data === undefined) continue;
    collected.push([key, entry]);
  }
  const trimmed = collected.slice(-MAX_PERSISTED_ENTRIES);
  let sliceStart = 0;
  while (sliceStart <= trimmed.length) {
    const payload = JSON.stringify({ v: 1, items: trimmed.slice(sliceStart) });
    if (payload.length <= MAX_STORAGE_CHARS) {
      try {
        window.localStorage.setItem(STORAGE_KEY, payload);
      } catch {
        // 配额不足时静默放弃落盘，保留内存缓存。
      }
      return;
    }
    sliceStart += Math.max(1, Math.ceil((trimmed.length - sliceStart) / 3));
  }
}

/** 合并批量预热写入，延迟 300ms 一次性刷入 localStorage，零主线程卡顿。 */
export function scheduleCatalogPersist(entries: Map<string, PersistedCacheEntry>): void {
  if (typeof window === "undefined") return;
  latestSource = entries;
  if (flushTimer !== null) return;
  flushTimer = window.setTimeout(flushNow, 300);
}

/** 镜像源或 CurseForge 密钥变更时同步清理已落盘的对应目录前缀。 */
export function clearPersistedCatalogPrefix(
  prefix: string,
  entries: Map<string, PersistedCacheEntry>,
): void {
  if (!prefixTouchesCatalog(prefix)) return;
  scheduleCatalogPersist(entries);
}
