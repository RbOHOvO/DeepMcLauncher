/** 以纯函数合并桌面快照、增量事件及 5,000 行日志窗口。 */
import type {
  AccountList, AppCapabilitiesEvent, AppConfig, DesktopAiFeedbackEvent, InstanceRecord, JavaRuntime,
  McLogBatch, McProcessStateEvent, TaskProgressBatch,
} from "@/api/types";
import { MAX_LOG_LINES, type AppState, type NavPage, type PendingL3, type ToastItem } from "./types";

export const initialState: AppState = {
  page: "home", initialized: false, config: null, accounts: { accounts: [], default_account_id: null },
  instances: [], selectedInstanceId: null, java: [], capabilities: { features: {}, ui_slots: [] },
  runningInstances: [], tasks: new Map(), logsByRun: new Map(), pendingL3: [],
  pendingAiFeedback: new Map(), toasts: [],
};

export type Action =
  | { type: "navigate"; page: NavPage }
  | { type: "initialized" }
  | { type: "config"; config: AppConfig }
  | { type: "accounts"; accounts: AccountList }
  | { type: "instances"; instances: InstanceRecord[] }
  | { type: "java"; java: JavaRuntime[] }
  | { type: "selectInstance"; id: string | null }
  | { type: "capabilities"; capabilities: AppCapabilitiesEvent }
  | { type: "process"; event: McProcessStateEvent; crash?: ToastItem }
  | { type: "tasks"; batch: TaskProgressBatch }
  | { type: "logs"; batch: McLogBatch }
  | { type: "approvals"; l3: PendingL3[]; feedback: DesktopAiFeedbackEvent[] }
  | { type: "dismissL3" | "dismissAiFeedback"; id: string }
  | { type: "toast"; toast: ToastItem }
  | { type: "dismissToast"; id: number };

const completedTasks = new Set(["completed", "cancelled", "failed"]);

export function appReducer(state: AppState, action: Action): AppState {
  switch (action.type) {
    case "navigate":
      return action.page === "assistant" && !state.capabilities.features.ai_workbench
        ? state : { ...state, page: action.page };
    case "initialized":
      return state.initialized ? state : { ...state, initialized: true };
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
      return { ...state, selectedInstanceId: action.id };
    case "capabilities":
      return {
        ...state, capabilities: action.capabilities,
        page: state.page === "assistant" && !action.capabilities.features.ai_workbench ? "home" : state.page,
      };
    case "tasks": {
      const tasks = new Map(state.tasks);
      for (const task of action.batch.tasks) {
        if (completedTasks.has(task.status)) tasks.delete(task.task_id);
        else tasks.set(task.task_id, task);
      }
      return { ...state, tasks };
    }
    case "logs": {
      const { run_id, seq, lines, dropped_frames } = action.batch;
      const previous = state.logsByRun.get(run_id);
      if (previous && seq <= previous.seq) return state;
      const retained = previous?.lines.slice(-Math.max(0, MAX_LOG_LINES - lines.length));
      const logsByRun = new Map(state.logsByRun);
      logsByRun.set(run_id, {
        seq,
        lines: lines.length >= MAX_LOG_LINES ? lines.slice(-MAX_LOG_LINES) : [...(retained ?? []), ...lines],
        droppedFrames: (previous?.droppedFrames ?? 0) + Math.max(dropped_frames, seq - (previous?.seq ?? 0) - 1),
      });
      return { ...state, logsByRun };
    }
    case "process": {
      const { event } = action;
      const runningInstances = [...state.runningInstances];
      const index = runningInstances.findIndex(({ run_id }) => run_id === event.run_id);
      if (event.state === "EXITED") {
        if (index !== -1) runningInstances.splice(index, 1);
      } else {
        const run = { ...event, state: event.state };
        if (index === -1) runningInstances.push(run);
        else runningInstances[index] = run;
      }
      return {
        ...state, runningInstances,
        toasts: action.crash ? [...state.toasts, action.crash] : state.toasts,
      };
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
    case "dismissL3":
      return { ...state, pendingL3: state.pendingL3.filter(({ request_id }) => request_id !== action.id) };
    case "dismissAiFeedback": {
      const pendingAiFeedback = new Map(state.pendingAiFeedback);
      pendingAiFeedback.delete(action.id);
      return { ...state, pendingAiFeedback };
    }
    case "toast":
      return { ...state, toasts: [...state.toasts, action.toast] };
    case "dismissToast":
      return { ...state, toasts: state.toasts.filter(({ id }) => id !== action.id) };
  }
}
