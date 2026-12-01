//! 以纯函数合并桌面快照、增量事件及 5,000 行日志窗口。
import type {
  AccountList, AppCapabilitiesEvent, AppConfig, CloseGuardRequest, DesktopAiFeedbackEvent, InstanceRecord, JavaRuntime,
  McLaunchStageEvent, McLogBatch, McProcessStateEvent, TaskProgressBatch,
} from "@/api/types";
import { appendLogLines, EMPTY_LOG } from "./logWindow";
import {
  type AppState,
  type CoreAppState,
  type CrashAlertState,
  type LiveStreamsState,
  type NavPage,
  type PendingL3,
  type PendingRepairRequest,
  type RunningInstance,
  type ToastItem,
  type VersionTabIntent,
} from "./types";

export const initialLiveState: LiveStreamsState = {
  tasks: new Map(),
  taskHistory: [],
  logsByRun: new Map(),
};

export const initialCoreState: CoreAppState = {
  page: "home",
  pageTick: false,
  visitedPages: [],
  initialized: false,
  config: null,
  accounts: { accounts: [], default_account_id: null },
  instances: [],
  selectedInstanceId: null,
  java: [],
  capabilities: { features: {}, ui_slots: [] },
  runningInstances: [],
  launchStages: {},
  crashAlert: null,
  versionTabIntent: null,
  assistantTarget: null,
  pendingRepairRequest: null,
  closeGuard: null,
  pendingL3: [],
  pendingAiFeedback: new Map(),
  toasts: [],
};

export const initialState: AppState = {
  ...initialCoreState,
  ...initialLiveState,
};

export type Action =
  | { type: "navigate"; page: NavPage }
  | { type: "openVersionAssistant"; target: NonNullable<AppState["assistantTarget"]> }
  | { type: "consumeAssistantTarget"; nonce: number }
  | { type: "closeGuard"; request: CloseGuardRequest | null }
  | { type: "initialized" }
  | {
    type: "hydrate";
    capabilities?: AppCapabilitiesEvent;
    config?: AppConfig;
    accounts?: AccountList;
    instances?: InstanceRecord[];
    java?: JavaRuntime[];
  }
  | { type: "config"; config: AppConfig }
  | { type: "accounts"; accounts: AccountList }
  | { type: "instances"; instances: InstanceRecord[] }
  | { type: "java"; java: JavaRuntime[] }
  | { type: "selectInstance"; id: string | null }
  | { type: "capabilities"; capabilities: AppCapabilitiesEvent }
  | { type: "syncActiveRuns"; runs: RunningInstance[] }
  | { type: "process"; event: McProcessStateEvent }
  | { type: "launchStage"; event: McLaunchStageEvent }
  | { type: "clearLaunchStage"; event: McLaunchStageEvent }
  | { type: "crashAlert"; alert: CrashAlertState | null }
  | { type: "crashAnalysis"; runId: string; result: Pick<CrashAlertState, "report" | "analyzeError"> }
  | { type: "openVersionTab"; intent: VersionTabIntent }
  | { type: "repairRequest"; request: PendingRepairRequest | null }
  | { type: "tasks"; batch: TaskProgressBatch }
  | { type: "clearTaskHistory" }
  | { type: "logs"; batch: McLogBatch }
  | { type: "approvals"; l3: PendingL3[]; feedback: DesktopAiFeedbackEvent[] }
  | { type: "syncPendingApprovals"; l3: PendingL3[]; feedback: DesktopAiFeedbackEvent[] }
  | { type: "dismissL3" | "dismissAiFeedback"; id: string }
  | { type: "toast"; toast: ToastItem }
  | { type: "dismissToast"; id: number };

const completedTasks = new Set(["completed", "cancelled", "failed", "PAUSED_NO_MIRROR"]);
const MAX_TASK_HISTORY = 12;
const MAX_LOG_RUNS = 8;

export function pruneLogBuffers(
  logsByRun: Map<string, AppState["logsByRun"] extends ReadonlyMap<string, infer V> ? V : never>,
  runningInstances: readonly RunningInstance[],
) {
  if (logsByRun.size <= MAX_LOG_RUNS) return;
  const activeIds = new Set(runningInstances.map((item) => item.run_id));
  for (const runId of logsByRun.keys()) {
    if (logsByRun.size <= MAX_LOG_RUNS) break;
    if (!activeIds.has(runId)) logsByRun.delete(runId);
  }
}

export function applyTaskBatchState(state: LiveStreamsState, batch: TaskProgressBatch): LiveStreamsState {
  if (!batch.tasks.length) return state;
  const tasks = new Map(state.tasks);
  let taskHistory = state.taskHistory;
  const now = Date.now();
  for (const task of batch.tasks) {
    if (completedTasks.has(task.status)) {
      tasks.delete(task.task_id);
      taskHistory = [
        { ...task, finished_at: now },
        ...taskHistory.filter((item) => item.task_id !== task.task_id),
      ].slice(0, MAX_TASK_HISTORY);
    } else {
      tasks.set(task.task_id, task);
    }
  }
  return { ...state, tasks, taskHistory };
}

export function applyLogBatchState(
  state: LiveStreamsState,
  batch: McLogBatch,
  runningInstances: readonly RunningInstance[],
): LiveStreamsState {
  if (batch.clone_id !== undefined) return state;
  const { run_id, seq, lines, dropped_frames } = batch;
  const previous = state.logsByRun.get(run_id);
  if (previous && seq <= previous.seq) return state;
  const nextLines = appendLogLines(previous?.lines ?? EMPTY_LOG, lines);
  const seqGap = Math.max(0, seq - (previous?.seq ?? 0) - 1);
  const droppedDelta = Math.max(0, dropped_frames, seqGap);
  const logsByRun = new Map(state.logsByRun);
  logsByRun.delete(run_id);
  logsByRun.set(run_id, {
    seq,
    lines: nextLines,
    droppedFrames: (previous?.droppedFrames ?? 0) + droppedDelta,
  });
  pruneLogBuffers(logsByRun, runningInstances);
  return { ...state, logsByRun };
}

export function pruneExitedLogState<T extends { logsByRun: LiveStreamsState["logsByRun"] }>(
  state: T,
  runningInstances: readonly RunningInstance[],
): T {
  if (state.logsByRun.size <= MAX_LOG_RUNS) return state;
  const logsByRun = new Map(state.logsByRun);
  pruneLogBuffers(logsByRun, runningInstances);
  return logsByRun.size === state.logsByRun.size ? state : { ...state, logsByRun };
}

function onPage(state: AppState, page: NavPage): AppState {
  if (page === state.page) return state;
  const visitedPages = page === "home" || state.visitedPages.includes(page)
    ? state.visitedPages : [...state.visitedPages, page];
  return { ...state, page, pageTick: !state.pageTick, visitedPages };
}

export function appReducer(state: AppState, action: Action): AppState {
  switch (action.type) {
    case "navigate":
      if (action.page === state.page) return state;
      return { ...onPage(state, action.page), versionTabIntent: null, assistantTarget: null };
    case "openVersionAssistant":
      return { ...onPage(state, "assistant"), versionTabIntent: null, assistantTarget: action.target };
    case "consumeAssistantTarget":
      return state.assistantTarget?.nonce === action.nonce ? { ...state, assistantTarget: null } : state;
    case "initialized":
      return state.initialized ? state : { ...state, initialized: true };
    case "hydrate": {
      let next = state;
      if (action.capabilities) next = appReducer(next, { type: "capabilities", capabilities: action.capabilities });
      if (action.config) next = { ...next, config: action.config };
      if (action.accounts) next = { ...next, accounts: action.accounts };
      if (action.instances) next = appReducer(next, { type: "instances", instances: action.instances });
      if (action.java) next = { ...next, java: action.java };
      return next.initialized ? next : { ...next, initialized: true };
    }
    case "config":
      return { ...state, config: action.config };
    case "accounts":
      return { ...state, accounts: action.accounts };
    case "instances": {
      const { instances } = action;
      const selectedInstanceId = instances.some(({ id }) => id === state.selectedInstanceId)
        ? state.selectedInstanceId : instances[0]?.id ?? null;
      return { ...state, instances, selectedInstanceId };
    }
    case "java":
      return { ...state, java: action.java };
    case "selectInstance":
      return state.selectedInstanceId === action.id && !state.versionTabIntent ? state
        : { ...state, selectedInstanceId: action.id, versionTabIntent: null };
    case "openVersionTab":
      return { ...onPage(state, "versions"), selectedInstanceId: action.intent.instanceId, versionTabIntent: action.intent };
    case "repairRequest":
      if (!action.request) return { ...state, pendingRepairRequest: null };
      if (!state.capabilities.features.ai_workbench) return state;
      return {
        ...onPage(state, "assistant"), selectedInstanceId: action.request.instanceId,
        pendingRepairRequest: action.request, versionTabIntent: null, assistantTarget: null,
      };
    case "capabilities":
      return {
        ...state,
        capabilities: action.capabilities,
        pendingRepairRequest: action.capabilities.features.ai_workbench ? state.pendingRepairRequest : null,
      };
    case "tasks": {
      const next = applyTaskBatchState(state, action.batch);
      return next === state ? state : { ...state, tasks: next.tasks, taskHistory: next.taskHistory };
    }
    case "clearTaskHistory":
      return state.taskHistory.length ? { ...state, taskHistory: [] } : state;
    case "logs": {
      const next = applyLogBatchState(state, action.batch, state.runningInstances);
      return next === state ? state : { ...state, logsByRun: next.logsByRun };
    }
    case "launchStage": {
      const { event } = action;
      if (!event.failed && event.stage !== "failed" && event.stage !== "cancelled") {
        return { ...state, launchStages: { ...state.launchStages, [event.instance_id]: event } };
      }
      const current = state.launchStages[event.instance_id];
      if (!current || (event.run_id && current.run_id && event.run_id !== current.run_id)) return state;
      return appReducer(state, { type: "clearLaunchStage", event: current });
    }
    case "clearLaunchStage": {
      const id = action.event.instance_id;
      if (state.launchStages[id] !== action.event) return state;
      const launchStages = { ...state.launchStages };
      delete launchStages[id];
      return { ...state, launchStages };
    }
    case "crashAlert":
      return { ...state, crashAlert: action.alert };
    case "crashAnalysis":
      if (state.crashAlert?.runId !== action.runId) return state;
      return { ...state, crashAlert: { ...state.crashAlert, ...action.result, loading: false } };
    case "syncActiveRuns": {
      const activeIds = new Set(action.runs.map(({ run_id }) => run_id));
      const retired = new Set(state.runningInstances.filter(({ run_id }) => !activeIds.has(run_id)).map(({ run_id }) => run_id));
      const launchStages = Object.fromEntries(Object.entries(state.launchStages).filter(([, stage]) =>
        !stage.run_id || !retired.has(stage.run_id)));
      return pruneExitedLogState({ ...state, runningInstances: action.runs, launchStages }, action.runs);
    }
    case "process": {
      const { event } = action;
      if (event.clone_id !== undefined) return state;
      const index = state.runningInstances.findIndex(({ run_id }) => run_id === event.run_id);
      const runningInstances = [...state.runningInstances];
      if (event.state === "EXITED") {
        if (index !== -1) runningInstances.splice(index, 1);
      } else {
        const run = { ...runningInstances[index], ...event, state: event.state };
        if (index === -1) runningInstances.push(run);
        else runningInstances[index] = run;
      }
      const next = { ...state, runningInstances };
      if (event.state !== "EXITED") return next;
      const stage = state.launchStages[event.instance_id];
      if (stage && (!stage.run_id || stage.run_id === event.run_id)) {
        const launchStages = { ...state.launchStages };
        delete launchStages[event.instance_id];
        next.launchStages = launchStages;
      }
      return pruneExitedLogState(next, runningInstances);
    }
    case "approvals": {
      const pendingL3 = new Map(state.pendingL3.map((item) => [item.request_id, item]));
      for (const item of action.l3) {
        const previous = pendingL3.get(item.request_id);
        if (!previous || previous.deadline > item.deadline) pendingL3.set(item.request_id, item);
      }
      const pendingAiFeedback = new Map(state.pendingAiFeedback);
      for (const item of action.feedback) pendingAiFeedback.set(item.request_id, item);
      return { ...state, pendingL3: [...pendingL3.values()], pendingAiFeedback };
    }
    case "syncPendingApprovals": {
      const prevL3 = new Map(state.pendingL3.map((item) => [item.request_id, item]));
      const pendingL3 = new Map<string, PendingL3>();
      for (const item of action.l3) {
        const previous = prevL3.get(item.request_id);
        const merged = previous && previous.deadline < item.deadline ? previous : item;
        pendingL3.set(merged.request_id, merged);
      }
      const pendingAiFeedback = new Map<string, DesktopAiFeedbackEvent>();
      for (const item of action.feedback) pendingAiFeedback.set(item.request_id, item);
      return { ...state, pendingL3: [...pendingL3.values()], pendingAiFeedback };
    }
    case "closeGuard":
      return { ...state, closeGuard: action.request };
    case "dismissL3": {
      if (!state.pendingL3.some(({ request_id }) => request_id === action.id)) return state;
      return { ...state, pendingL3: state.pendingL3.filter(({ request_id }) => request_id !== action.id) };
    }
    case "dismissAiFeedback": {
      if (!state.pendingAiFeedback.has(action.id)) return state;
      const pendingAiFeedback = new Map(state.pendingAiFeedback);
      pendingAiFeedback.delete(action.id);
      return { ...state, pendingAiFeedback };
    }
    case "toast": {
      const incoming = action.toast;
      const deduped = state.toasts.filter(
        (item) => !(item.tone === incoming.tone && item.message === incoming.message && item.error?.code === incoming.error?.code),
      );
      return { ...state, toasts: [...deduped, incoming].slice(-6) };
    }
    case "dismissToast": {
      if (!state.toasts.some(({ id }) => id === action.id)) return state;
      return { ...state, toasts: state.toasts.filter(({ id }) => id !== action.id) };
    }
  }
}
