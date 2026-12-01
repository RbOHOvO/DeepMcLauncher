/** 下载工作区共享只读查询入口：底层复用全应用响应式 dataCache，实现去重、跨页同步与零延迟切页。 */
import { useMemo } from "react";
import { dmcCall } from "@/api/dmc";
import {
  cmdKey, invalidatePrefix, useCachedQuery,
} from "@/state/dataCache";

/** 镜像或网络设置切换时失效版本清单、加载器列表及在线市场查询缓存，保持与最新下载源同步。 */
export function invalidateDownloadMirrorCaches(): void {
  invalidatePrefix("mc.list_versions:");
  invalidatePrefix("mc.list_loader_versions:");
  invalidateDownloadContentCaches();
}

/** CurseForge API Key 保存或清除后失效市场搜索、项目详情与发布版本缓存。 */
export function invalidateDownloadContentCaches(): void {
  invalidatePrefix("content.search:");
  invalidatePrefix("content.get_project:");
  invalidatePrefix("content.list_versions:");
}

export function useDownloadQuery<T>(
  command: string,
  params: Record<string, unknown> | null,
  delay = 0,
  keepPrevious = false,
  forceRefreshOnRetry = false,
) {
  const key = useMemo(() => params === null ? null : cmdKey(command, params), [command, params]);
  const loader = () => dmcCall<T>(command, params ?? undefined);
  const forceLoader = forceRefreshOnRetry
    ? () => dmcCall<T>(command, { ...params, force_refresh: true })
    : undefined;

  return useCachedQuery<T>(key, loader, {
    debounceMs: delay,
    keepPrevious,
    forceLoader,
  });
}
