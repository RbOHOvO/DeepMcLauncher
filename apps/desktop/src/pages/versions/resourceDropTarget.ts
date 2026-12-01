/** 追踪版本管理「资源」页当前激活的子品类目录，供全局拖放器自动路由本地 .zip 资源包与光影包。 */
import { useSyncExternalStore } from "react";
import type { LocalResourceKind } from "@/api/types";

let activeDropTarget: LocalResourceKind | null = null;
const listeners = new Set<() => void>();

export function setActiveResourceDropTarget(kind: LocalResourceKind | null): void {
  if (activeDropTarget === kind) return;
  activeDropTarget = kind;
  for (const listener of listeners) listener();
}

export function getActiveResourceDropTarget(): LocalResourceKind | null {
  return activeDropTarget;
}

export function useActiveResourceDropTarget(): LocalResourceKind | null {
  return useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => { listeners.delete(listener); };
    },
    () => activeDropTarget,
  );
}
