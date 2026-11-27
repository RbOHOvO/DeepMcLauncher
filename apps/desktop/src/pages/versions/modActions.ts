/** 面向 PCL2 体验的 0ms 乐观模组与更新操作队列：启停/删除即时生效、单版本串行防锁冲突、更新同步写回并支持一键撤销。 */
import { dmcCall, toDmcError } from "@/api/dmc";
import {
  diskSpaceKey,
  fetchCached,
  invalidatePrefix,
  modListKey,
  modUpdatesKey,
  peekCached,
  setCached,
  snapshotListKey,
  trashListKey,
} from "@/state/dataCache";

export interface InstalledMod {
  file_name: string;
  rel_path: string;
  enabled: boolean;
  size_bytes: number;
  mod_id?: string;
  display_name?: string;
  version?: string;
  description?: string;
  authors?: string[];
  icon_data_url?: string;
  mcmod_url?: string;
  modrinth_url?: string;
}

export interface ModUpdateRelease {
  id: string;
  project_id: string;
  version_number: string;
  date_published: string;
  game_versions?: string[];
  loaders?: string[];
  files?: unknown[];
}

export interface ModUpdateItem {
  installed: InstalledMod;
  current: ModUpdateRelease;
  latest: ModUpdateRelease;
  file: {
    filename: string;
    url: string;
    primary: boolean;
    size: number;
    hashes: Record<string, string>;
  };
}

export interface UpdatePlan {
  updatable: ModUpdateItem[];
  up_to_date: string[];
  needs_manual_selection: string[];
  unmatched_local: string[];
}

export interface UndoRemoveInfo {
  snapshotId: string;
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

export function formatModError(failure: unknown): string {
  if (failure instanceof Error) return failure.message;
  const { code, message, hint } = toDmcError(failure);
  if (code === "INSTANCE_BUSY" && /unfinished operation|pending_op|未完成|未恢复/i.test(message)) {
    return "版本有未完成的写入。请在「配置快照」中检查并恢复中断操作。";
  }
  return [code, message.replaceAll("实例", "版本"), hint?.replaceAll("实例", "版本")]
    .filter(Boolean)
    .join(" · ");
}

export function renameForToggle(fileName: string, enable: boolean): string {
  const isDisabled = /\.disabled$/i.test(fileName);
  if (enable) return isDisabled ? fileName.slice(0, -".disabled".length) : fileName;
  return isDisabled ? fileName : `${fileName}.disabled`;
}

function enqueue(instanceId: string, task: () => Promise<void>, onIdle: () => void): void {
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

/** 0ms 乐观启停单个或批量模组：立即切换界面与首页计数，后台串行落盘并同步刷新快照。 */
export function toggleModsInstant(
  instanceId: string,
  fileNames: string[],
  enable: boolean,
  callbacks: { onError: (message: string) => void },
): void {
  const current = peekCached<InstalledMod[]>(modListKey(instanceId));
  if (!current?.length) return;
  const targetSet = new Set(fileNames);
  const ops: { fileName: string; enable: boolean }[] = [];
  const renamed = new Map<string, { nextFile: string; enable: boolean }>();
  const next = current.map((item) => {
    if (!targetSet.has(item.file_name) || item.enabled === enable) return item;
    ops.push({ fileName: item.file_name, enable });
    const nextFile = renameForToggle(item.file_name, enable);
    renamed.set(item.file_name, { nextFile, enable });
    return {
      ...item,
      file_name: nextFile,
      rel_path: `mods/${nextFile}`,
      enabled: enable,
    };
  });
  if (!ops.length) return;

  setCached(modListKey(instanceId), next);
  patchCachedUpdatesOnToggle(instanceId, renamed);

  enqueue(
    instanceId,
    async () => {
      try {
        for (const op of ops) {
          await dmcCall<MutationResult>("mod.toggle", {
            instance_id: instanceId,
            file_name: op.fileName,
            enable: op.enable,
          });
        }
      } catch (failure) {
        callbacks.onError(formatModError(failure));
        await reloadModsFromDisk(instanceId).catch(() => undefined);
      }
    },
    () => {
      invalidatePrefix(snapshotListKey(instanceId));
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

  enqueue(
    instanceId,
    async () => {
      let firstSnapshot: string | null = null;
      try {
        for (const entry of items) {
          const result = await dmcCall<MutationResult>("mod.remove", {
            instance_id: instanceId,
            file_name: entry.fileName,
          });
          if (!firstSnapshot && result?.pre_snapshot_id) {
            firstSnapshot = result.pre_snapshot_id;
          }
        }
        if (firstSnapshot) {
          callbacks.onUndoReady({ snapshotId: firstSnapshot, count: items.length, label });
        }
      } catch (failure) {
        callbacks.onError(formatModError(failure));
        await reloadModsFromDisk(instanceId).catch(() => undefined);
      }
    },
    () => {
      invalidatePrefix(snapshotListKey(instanceId));
      invalidatePrefix(trashListKey());
      invalidatePrefix(diskSpaceKey());
    },
  );
}

/** 一键撤销刚移除的模组（基于移除前自动生成的轻快照原样还原）。 */
export function undoRemoveInstant(
  instanceId: string,
  snapshotId: string,
  callbacks: { onDone?: () => void; onError: (message: string) => void },
): void {
  enqueue(
    instanceId,
    async () => {
      try {
        await dmcCall("snapshot.rollback", {
          instance_id: instanceId,
          snapshot_id: snapshotId,
          skip_missing: false,
        });
        await reloadModsFromDisk(instanceId);
        callbacks.onDone?.();
      } catch (failure) {
        callbacks.onError(formatModError(failure));
      }
    },
    () => {
      invalidatePrefix(snapshotListKey(instanceId));
      invalidatePrefix(trashListKey());
      invalidatePrefix(diskSpaceKey());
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
  invalidatePrefix(snapshotListKey(instanceId));
  invalidatePrefix(trashListKey());
  invalidatePrefix(diskSpaceKey());
}
