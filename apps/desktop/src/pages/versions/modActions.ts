/** 串行提交同一版本的模组改动，同步乐观列表、更新徽标与撤销快照。 */
import { dmcCall, toDmcError } from "@/api/dmc";
import {
  diskSpaceKey,
  fetchCached,
  invalidatePrefix,
  jarInspectKey,
  modListKey,
  modMissingDepsPrefix,
  modUpdatesKey,
  peekCached,
  setCached,
  snapshotListKey,
  trashListKey,
} from "@/state/dataCache";

import { baseFileName, type InstalledMod, type ModUpdateItem, type UpdatePlan } from "./modFiles";

export interface UndoRemoveInfo {
  instanceId: string;
  snapshotId: string;
  expectedRev: number;
  count: number;
  label: string;
}

interface MutationResult {
  mutation_rev: number;
  pre_snapshot_id?: string | null;
}

interface InstanceQueue {
  tail: Promise<void>;
  depth: number;
}

const queues = new Map<string, InstanceQueue>();
export function hasPendingModMutation(instanceId: string): boolean {
  return queues.has(instanceId);
}

const undoConflict = "该版本在此期间有其他变更，为防止误撤回后续改动已中止撤销，请前往「配置快照」查看快照历史并恢复。";

export function formatModError(failure: unknown): string {
  if (failure instanceof Error) return failure.message.replaceAll("实例", "版本");
  const { code, message, hint } = toDmcError(failure);
  if (code === "INSTANCE_BUSY" && /unfinished operation|pending_op|未完成|未恢复/i.test(message)) {
    return "版本有未完成的写入。请在「配置快照」中检查并恢复中断操作。";
  }
  return [code, message.replaceAll("实例", "版本"), hint?.replaceAll("实例", "版本")]
    .filter(Boolean)
    .join(" · ");
}

function renameForToggle(fileName: string, enable: boolean): string {
  if (enable) return baseFileName(fileName);
  return /\.disabled$/i.test(fileName) ? fileName : `${fileName}.disabled`;
}

// 同一版本只有一把写锁；队列清空后才通知界面重新读取快照。
function enqueueModMutation(instanceId: string, task: () => Promise<void>, onIdle: () => void): void {
  const entry = queues.get(instanceId) ?? { tail: Promise.resolve(), depth: 0 };
  entry.depth += 1;
  entry.tail = entry.tail.then(task, task).finally(() => {
    entry.depth -= 1;
    if (entry.depth <= 0) {
      queues.delete(instanceId);
      onIdle();
    }
  });
  queues.set(instanceId, entry);
}

function invalidateModMetadata(instanceId: string) {
  invalidatePrefix(jarInspectKey(instanceId));
  invalidatePrefix(modMissingDepsPrefix(instanceId));
  invalidatePrefix(snapshotListKey(instanceId));
}

function invalidateStorageUsage() {
  invalidatePrefix(trashListKey());
  invalidatePrefix(diskSpaceKey());
}

export function reloadModsFromDisk(instanceId: string): Promise<InstalledMod[]> {
  return fetchCached(
    modListKey(instanceId),
    () => dmcCall<InstalledMod[]>("mod.list", { instance_id: instanceId }),
    { force: true },
  );
}

/** 同步修补缓存中的更新计划文件名，确保启停/删除后已检测到的更新徽标保持准确对齐。 */
function patchCachedUpdatesOnToggle(instanceId: string, renamed: Map<string, { nextFile: string; enable: boolean }>) {
  const plan = peekCached<UpdatePlan>(modUpdatesKey(instanceId));
  if (!plan) return;
  const mapName = (name: string) => renamed.get(name)?.nextFile ?? name;
  setCached(modUpdatesKey(instanceId), {
    updatable: plan.updatable.map((item) => {
      const hit = renamed.get(item.installed.file_name);
      if (!hit) return item;
      return {
        ...item,
        installed: {
          ...item.installed,
          file_name: hit.nextFile,
          rel_path: `mods/${hit.nextFile}`,
          enabled: hit.enable,
        },
      };
    }),
    up_to_date: plan.up_to_date.map(mapName),
    needs_manual_selection: plan.needs_manual_selection.map(mapName),
    unmatched_local: plan.unmatched_local.map(mapName),
  });
}

function patchCachedUpdatesOnRemove(instanceId: string, removed: Set<string>) {
  const plan = peekCached<UpdatePlan>(modUpdatesKey(instanceId));
  if (!plan) return;
  setCached(modUpdatesKey(instanceId), {
    updatable: plan.updatable.filter((item) => !removed.has(item.installed.file_name)),
    up_to_date: plan.up_to_date.filter((name) => !removed.has(name)),
    needs_manual_selection: plan.needs_manual_selection.filter((name) => !removed.has(name)),
    unmatched_local: plan.unmatched_local.filter((name) => !removed.has(name)),
  });
}

/** 0ms 乐观启停单个或批量模组：立即切换界面与首页计数，后台串行落盘并同步刷新快照与体检。 */
export function toggleModsInstant(
  instanceId: string,
  fileNames: string[],
  enable: boolean,
  callbacks: { onError: (message: string) => void; onSettled?: () => void },
): void {
  const current = peekCached<InstalledMod[]>(modListKey(instanceId));
  if (!current?.length) return;
  const targetSet = new Set(fileNames);
  const occupied = new Set(current.map(({ file_name }) => file_name));
  const renamed = new Map<string, { nextFile: string; enable: boolean }>();
  const next = current.map((item) => {
    if (!targetSet.has(item.file_name) || item.enabled === enable) return item;
    const nextFile = renameForToggle(item.file_name, enable);
    renamed.set(item.file_name, { nextFile, enable });
    return {
      ...item,
      file_name: nextFile,
      rel_path: `mods/${nextFile}`,
      enabled: enable,
    };
  });
  if (!renamed.size) return;
  if ([...renamed.values()].some(({ nextFile }) => occupied.has(nextFile))) {
    callbacks.onError("目标模组文件名已存在，请先处理同名文件。");
    return;
  }

  setCached(modListKey(instanceId), next);
  patchCachedUpdatesOnToggle(instanceId, renamed);

  enqueueModMutation(
    instanceId,
    async () => {
      try {
        for (const fileName of renamed.keys()) {
          await dmcCall<MutationResult>("mod.toggle", {
            instance_id: instanceId,
            file_name: fileName,
            enable,
          });
        }
      } catch (failure) {
        invalidatePrefix(modUpdatesKey(instanceId));
        callbacks.onError(formatModError(failure));
        await reloadModsFromDisk(instanceId).catch(() => undefined);
      }
    },
    () => {
      invalidateModMetadata(instanceId);
      callbacks.onSettled?.();
    },
  );
}

/** 0ms 乐观移入回收区：立即从列表移除，落盘完成后回传前置快照供底栏一键撤销。 */
export function removeModsInstant(
  instanceId: string,
  items: { fileName: string; displayName: string }[],
  callbacks: {
    onUndoReady: (info: UndoRemoveInfo) => void;
    onError: (message: string) => void;
    onSettled?: () => void;
  },
): void {
  if (!items.length) return;
  const current = peekCached<InstalledMod[]>(modListKey(instanceId));
  if (!current?.length) return;
  const removeSet = new Set(items.map((entry) => entry.fileName));
  const next = current.filter((item) => !removeSet.has(item.file_name));
  if (next.length === current.length) return;

  setCached(modListKey(instanceId), next);
  patchCachedUpdatesOnRemove(instanceId, removeSet);
  const label = items.length === 1 ? items[0].displayName : `${items.length} 个模组`;

  enqueueModMutation(
    instanceId,
    async () => {
      let firstSnapshot: string | null = null;
      let finalRev: number | undefined;
      let contiguous = true;
      try {
        for (const entry of items) {
          const result = await dmcCall<MutationResult>("mod.remove", {
            instance_id: instanceId,
            file_name: entry.fileName,
          });
          if (finalRev === undefined) firstSnapshot = result.pre_snapshot_id ?? null;
          // CLI 或助手也可能在两次单文件提交之间修改同一版本。
          if (!Number.isSafeInteger(result.mutation_rev)
            || (finalRev !== undefined && result.mutation_rev !== finalRev + 1)) contiguous = false;
          finalRev = result.mutation_rev;
        }
        if (!contiguous) {
          callbacks.onError(undoConflict);
        } else if (firstSnapshot && finalRev !== undefined) {
          callbacks.onUndoReady({ instanceId, snapshotId: firstSnapshot, expectedRev: finalRev, count: items.length, label });
        }
      } catch (failure) {
        invalidatePrefix(modUpdatesKey(instanceId));
        callbacks.onError(formatModError(failure));
        await reloadModsFromDisk(instanceId).catch(() => undefined);
      }
    },
    () => {
      invalidateModMetadata(instanceId);
      invalidateStorageUsage();
      callbacks.onSettled?.();
    },
  );
}

/** 一键撤销刚移除的模组（基于移除前自动生成的轻快照原样还原）。 */
export function undoRemoveInstant(
  { instanceId, snapshotId, expectedRev }: UndoRemoveInfo,
  callbacks: { onDone?: () => void; onError: (message: string) => void; onSettled?: () => void },
): void {
  invalidatePrefix(modUpdatesKey(instanceId));
  enqueueModMutation(
    instanceId,
    async () => {
      try {
        await dmcCall("snapshot.rollback", {
          instance_id: instanceId,
          snapshot_id: snapshotId,
          expected_rev: expectedRev,
          skip_missing: false,
        });
        await reloadModsFromDisk(instanceId);
        callbacks.onDone?.();
      } catch (failure) {
        callbacks.onError(toDmcError(failure).code === "CLONE_BASE_CONFLICT" ? undoConflict : formatModError(failure));
      }
    },
    () => {
      invalidateModMetadata(instanceId);
      invalidateStorageUsage();
      callbacks.onSettled?.();
    },
  );
}

/** 按 PCL2 方式应用单个或批量模组更新，完成后同步刷新模组列表并清除已更新条目的徽标。 */
export async function applyModUpdates(
  instanceId: string,
  items: ModUpdateItem[],
): Promise<void> {
  if (!items.length) return;
  const plan: UpdatePlan = {
    updatable: items,
    up_to_date: [],
    needs_manual_selection: [],
    unmatched_local: [],
  };
  await dmcCall<MutationResult>("mod.batch_update", { instance_id: instanceId, plan });
  const doneSet = new Set(items.map((item) => item.installed.file_name));
  const cached = peekCached<UpdatePlan>(modUpdatesKey(instanceId));
  if (cached) {
    setCached(modUpdatesKey(instanceId), {
      ...cached,
      updatable: cached.updatable.filter((item) => !doneSet.has(item.installed.file_name)),
      up_to_date: [
        ...cached.up_to_date,
        ...items.map((item) => (item.installed.enabled ? item.file.filename : `${item.file.filename}.disabled`)),
      ],
    });
  }
  await reloadModsFromDisk(instanceId);
  invalidateModMetadata(instanceId);
  invalidateStorageUsage();
}
