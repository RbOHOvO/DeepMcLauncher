/** 高频日志（50ms）与下载进度（100ms）独立订阅中心，避免穿透重渲染全应用页面。 */
import { createContext, useCallback, useContext, useSyncExternalStore } from "react";
import type { ActiveTasksSnapshot, McLogBatch, TaskProgressBatch, TaskProgressItem } from "@/api/types";
import {
  applyLogBatchState, applyTaskBatchState, initialLiveState, pruneExitedLogState,
} from "./reducer";
import type {
  LiveStreamsState, LogRingBuffer, RunningInstance, TaskHistoryItem,
} from "./types";

const INSTALLING_TASK_LABELS = new Set([
  "mc.install_instance",
  "mc.change_loader",
  "mc.verify_instance",
  "instance.import",
  "instance.import_external_mc",
]);

export interface LiveStreamsHub {
  getState: () => LiveStreamsState;
  getTasksView: () => { tasks: ReadonlyMap<string, TaskProgressItem>; taskHistory: TaskHistoryItem[] };
  getInstallingTaskIds: () => ReadonlySet<string>;
  subscribeTasks: (listener: () => void) => () => void;
  subscribeLogs: (runId: string, listener: () => void) => () => void;
  beginTaskSnapshot: () => (snapshot?: ActiveTasksSnapshot) => void;
  applyTasks: (batch: TaskProgressBatch) => void;
  clearHistory: () => void;
  applyLogs: (batch: McLogBatch, running: readonly RunningInstance[]) => void;
  pruneExitedLogs: (running: readonly RunningInstance[]) => void;
}

export function createLiveStreamsHub(): LiveStreamsHub {
  let state: LiveStreamsState = initialLiveState;
  let tasksView = { tasks: state.tasks, taskHistory: state.taskHistory };
  let installingSet: ReadonlySet<string> = new Set();
  let installingKey = "";
  let snapshotOnlyInstalls = new Set<string>();
  let taskEvents: Map<string, TaskProgressItem> | undefined;
  const taskSubs = new Set<() => void>();
  const logSubs = new Map<string, Set<() => void>>();

  const recomputeInstalling = (tasks: ReadonlyMap<string, TaskProgressItem>) => {
    const ids = new Set(snapshotOnlyInstalls);
    for (const task of tasks.values()) {
      if (task.instance_id && INSTALLING_TASK_LABELS.has(task.label)) ids.add(task.instance_id);
    }
    const key = [...ids].sort().join("|");
    if (key !== installingKey) {
      installingKey = key;
      installingSet = ids;
    }
  };

  const notifyTasks = () => {
    tasksView = { tasks: state.tasks, taskHistory: state.taskHistory };
    recomputeInstalling(state.tasks);
    for (const fn of taskSubs) fn();
  };
  const publishLogs = (next: LiveStreamsState) => {
    if (next === state) return;
    const previous = state.logsByRun;
    state = next;
    for (const [runId, listeners] of logSubs) {
      // Pruning an old run must also wake its viewport so it can fall back to disk.
      if (previous.get(runId) !== next.logsByRun.get(runId)) {
        for (const notify of listeners) notify();
      }
    }
  };

  return {
    getState: () => state,
    getTasksView: () => tasksView,
    getInstallingTaskIds: () => installingSet,
    subscribeTasks: (listener) => {
      taskSubs.add(listener);
      return () => { taskSubs.delete(listener); };
    },
    subscribeLogs: (runId, listener) => {
      const listeners = logSubs.get(runId) ?? new Set();
      logSubs.set(runId, listeners);
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
        if (!listeners.size) logSubs.delete(runId);
      };
    },
    beginTaskSnapshot: () => {
      const events = new Map<string, TaskProgressItem>();
      taskEvents = events;
      return (snapshot) => {
        if (taskEvents !== events) return;
        taskEvents = undefined;
        if (!snapshot || !Array.isArray(snapshot.tasks)) return;
        const tasks = new Map(snapshot.tasks.map((task) => [task.task_id, task]));
        snapshotOnlyInstalls = new Set(snapshot.installing_instances);
        for (const task of [...tasks.values(), ...events.values()]) {
          if (task.instance_id && INSTALLING_TASK_LABELS.has(task.label)) {
            snapshotOnlyInstalls.delete(task.instance_id);
          }
        }
        const merged = applyTaskBatchState({ ...state, tasks }, { tasks: [...events.values()], dropped_frames: 0 });
        state = { ...state, tasks: merged.tasks };
        notifyTasks();
      };
    },
    applyTasks: (batch) => {
      for (const task of batch.tasks) {
        taskEvents?.set(task.task_id, task);
        if (task.instance_id && INSTALLING_TASK_LABELS.has(task.label)) {
          snapshotOnlyInstalls.delete(task.instance_id);
        }
      }
      const next = applyTaskBatchState(state, batch);
      if (next === state) return;
      state = next;
      notifyTasks();
    },
    clearHistory: () => {
      if (!state.taskHistory.length) return;
      state = { ...state, taskHistory: [] };
      notifyTasks();
    },
    applyLogs: (batch, running) => publishLogs(applyLogBatchState(state, batch, running)),
    pruneExitedLogs: (running) => publishLogs(pruneExitedLogState(state, running)),
  };
}

export const LiveStreamsContext = createContext<LiveStreamsHub | null>(null);

function useLiveStreamsHub(): LiveStreamsHub {
  const hub = useContext(LiveStreamsContext);
  if (!hub) throw new Error("AppProvider 尚未挂载。");
  return hub;
}

/** 独立订阅在途任务与最近历史（仅任务中心与下载进度条挂载点按需重渲染，与 20Hz 日志隔离）。 */
export function useLiveTasks(): { tasks: ReadonlyMap<string, TaskProgressItem>; taskHistory: TaskHistoryItem[] } {
  const hub = useLiveStreamsHub();
  return useSyncExternalStore(hub.subscribeTasks, hub.getTasksView);
}

/** 仅订阅在途任务整数计数（10Hz 字节/速率跳动期间计数不变，组件 0 重渲染）。 */
export function useActiveTaskCount(): number {
  const hub = useLiveStreamsHub();
  return useSyncExternalStore(hub.subscribeTasks, () => hub.getState().tasks.size);
}

/** 仅订阅处于核心安装/导入中的版本 ID 集合（仅在集合成员增减时通知）。 */
export function useInstallingTaskInstanceIds(): ReadonlySet<string> {
  const hub = useLiveStreamsHub();
  return useSyncExternalStore(hub.subscribeTasks, hub.getInstallingTaskIds);
}

/** 按单个 run_id 精确订阅实时游戏日志环形缓冲（其他 run 日志与下载进度均不触发重渲染）。 */
export function useRunLogBuffer(runId: string, active = true): LogRingBuffer | undefined {
  const hub = useLiveStreamsHub();
  const getSnapshot = useCallback(
    () => (runId ? hub.getState().logsByRun.get(runId) : undefined),
    [hub, runId],
  );
  const subscribe = useCallback((listener: () => void) =>
    active && runId ? hub.subscribeLogs(runId, listener) : () => {}, [hub, runId, active]);
  return useSyncExternalStore(subscribe, getSnapshot);
}
