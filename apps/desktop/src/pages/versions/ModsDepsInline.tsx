//! 在资源工具栏显示共享缓存中的待确认前置数量。
import { ModsDepsPanel } from "./chunks";
import { preloadOnIntent } from "@/components/preloadable";
import { useCallback, useMemo } from "react";
import { dmcCall } from "@/api/dmc";
import type { InspectionAnomaly, InspectionReport } from "@/api/types";
import { jarInspectKey, useCachedQuery } from "@/state/dataCache";
import { normalizeDepId, useIgnoredDeps } from "@/state/ignoredDeps";

export type MissingDepAnomaly = Extract<InspectionAnomaly, { kind: "MISSING_DEPENDENCY" }>;

export interface InstanceDepsState {
  activeDeps: MissingDepAnomaly[];
  ignoredDeps: MissingDepAnomaly[];
  signature: string;
  retryInspect: () => void;
}

/** 读取当前版本的 `jar.inspect` 缺失前置，并按用户的忽略列表分为待确认与已忽略两组。 */
export function useInstanceMissingDeps(instanceId: string): InstanceDepsState {
  const loadInspect = useCallback(
    () => dmcCall<InspectionReport>("jar.inspect", { instance_id: instanceId }),
    [instanceId],
  );
  const inspectQuery = useCachedQuery<InspectionReport>(jarInspectKey(instanceId), loadInspect);
  const ignoredIds = useIgnoredDeps(instanceId);

  const { activeDeps, ignoredDeps } = useMemo(() => {
    const ignored = new Set(ignoredIds.map(normalizeDepId));
    const activeDeps: MissingDepAnomaly[] = [];
    const ignoredDeps: MissingDepAnomaly[] = [];
    for (const item of inspectQuery.data?.anomalies ?? []) {
      if (item.kind !== "MISSING_DEPENDENCY" || item.is_virtual_env) continue;
      const group = ignored.has(normalizeDepId(item.target_mod_id)) ? ignoredDeps : activeDeps;
      group.push(item);
    }
    return { activeDeps, ignoredDeps };
  }, [inspectQuery.data, ignoredIds]);
  const signature = useMemo(
    () => activeDeps
      .map((dep) => `${dep.target_mod_id}:${(dep.alternatives ?? []).join("+")}:${dep.required_ranges.join(",")}`)
      .sort()
      .join("|"),
    [activeDeps],
  );

  return {
    activeDeps,
    ignoredDeps,
    signature,
    retryInspect: inspectQuery.retry,
  };
}

/** 融入 `.filter-chips` 工具栏的克制前置状态胶囊，默认折叠不打断其他标签页。 */
export function ModsDepsChip({
  count,
  open,
  onToggle,
}: {
  count: number;
  open: boolean;
  onToggle: () => void;
}) {
  if (count <= 0) return null;
  return (
    <button
      type="button"
      className={`chip-btn v-deps-chip${open ? " sel" : ""}`}
      aria-expanded={open}
      aria-controls="v-deps-panel"
      title={`检测到 ${count} 项待确认模组前置，点击展开详情或按需忽略`}
      {...preloadOnIntent(ModsDepsPanel.preload)} onClick={onToggle}
    >
      <span className="v-deps-dot" aria-hidden="true" />
      前置<span className="chip-cnt mono">{count}</span>
    </button>
  );
}
