/** 下载工作区共享只读查询入口：底层复用全应用响应式 dataCache，实现去重、跨页同步与零延迟切页。 */
import { useCallback, useMemo } from "react";
import { dmcCall } from "@/api/dmc";
import {
  cmdKey, DEFAULT_TTL_MS, invalidatePrefix, prefetchCommand, useCachedQuery,
} from "@/state/dataCache";

/** 静默预热核心清单、加载器列表与市场页面，与页面内查询共享同一键和在途 Promise。 */
export function prefetchDownloadQuery<T>(
  command: string,
  params: Record<string, unknown>,
): Promise<T | undefined> {
  return prefetchCommand<T>(command, params, DEFAULT_TTL_MS);
}

/** 镜像或网络设置切换时失效版本清单与加载器列表缓存，保持与最新下载源同步。 */
export function invalidateDownloadMirrorCaches(): void {
  invalidatePrefix("mc.list_versions:");
  invalidatePrefix("mc.list_loader_versions:");
}

export function useDownloadQuery<T>(
  command: string,
  params: Record<string, unknown> | null,
  delay = 0,
  keepPrevious = false,
  forceRefreshOnRetry = false,
) {
  const key = params === null ? null : cmdKey(command, params);
  const stableParams = useMemo(() => (key && params ? params : null), [key]);
  const loader = useCallback(
    () => dmcCall<T>(command, stableParams ?? undefined),
    [command, stableParams],
  );
  const forceLoader = useMemo(() => {
    if (!forceRefreshOnRetry) return undefined;
    return () => dmcCall<T>(command, { ...(stableParams ?? {}), force_refresh: true });
  }, [command, stableParams, forceRefreshOnRetry]);

  return useCachedQuery<T>(key, loader, {
    ttlMs: DEFAULT_TTL_MS,
    debounceMs: delay,
    keepPrevious,
    forceLoader,
  });
}
