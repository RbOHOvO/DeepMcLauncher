//! 桌面导航、任务、运行日志与审批队列的共享状态。
import type { LogWindow } from "./logWindow";
import type {
  AccountList, AiStreamDeltaEvent, AppCapabilitiesEvent, AppConfig, DesktopAiFeedbackEvent,
  CloseGuardRequest, CrashReport, FeedbackDecision, UiSettings, DesktopL3ApprovalEvent, DmcError, InstanceRecord, JavaRuntime, McLaunchStageEvent,
  McProcessStateEvent, TaskProgressItem,
} from "@/api/types";

export type NavPage = "home" | "versions" | "downloads" | "assistant" | "settings";

export interface RunningInstance extends Omit<McProcessStateEvent, "state"> {
  state: "STARTING" | "RUNNING";
  pid?: number;
}

export interface CrashAlertState {
  instanceId: string;
  instanceName: string;
  runId: string;
  exitCode?: number;
  message?: string;
  loading: boolean;
  report?: CrashReport;
  analyzeError?: string;
}

export interface AssistantTarget {
  instanceId: string;
  nonce: number;
}

export interface VersionTabIntent {
  instanceId: string;
  tabIndex: number;
  runId?: string;
  nonce: number;
}

export interface PendingRepairRequest {
  instanceId: string;
  runId: string;
  summaryZh: string;
  prompt: string;
  nonce: number;
}

export const MAX_LOG_LINES = 5_000;

export interface LogRingBuffer {
  readonly lines: LogWindow;
  readonly seq: number;
  readonly droppedFrames: number;
}

export interface ToastItem {
  id: number;
  message: string;
  tone: "info" | "success" | "error";
  error?: DmcError;
  retryAction?: "authlib_injector";
}

export interface PendingL3 extends DesktopL3ApprovalEvent {
  deadline: number;
}

export interface TaskHistoryItem extends TaskProgressItem {
  finished_at: number;
}

export interface LiveStreamsState {
  tasks: ReadonlyMap<string, TaskProgressItem>;
  taskHistory: TaskHistoryItem[];
  logsByRun: ReadonlyMap<string, LogRingBuffer>;
}

export interface CoreAppState {
  page: NavPage;
  pageTick: boolean;
  visitedPages: readonly Exclude<NavPage, "home">[];
  initialized: boolean;
  config: AppConfig | null;
  accounts: AccountList;
  instances: InstanceRecord[];
  selectedInstanceId: string | null;
  java: JavaRuntime[];
  capabilities: AppCapabilitiesEvent;
  runningInstances: RunningInstance[];
  launchStages: Readonly<Record<string, McLaunchStageEvent>>;
  crashAlert: CrashAlertState | null;
  versionTabIntent: VersionTabIntent | null;
  assistantTarget: AssistantTarget | null;
  pendingRepairRequest: PendingRepairRequest | null;
  closeGuard: CloseGuardRequest | null;
  pendingL3: PendingL3[];
  pendingAiFeedback: ReadonlyMap<string, DesktopAiFeedbackEvent>;
  toasts: ToastItem[];
}

export interface AppState extends CoreAppState, LiveStreamsState {}

export type AiStreamListener = (event: AiStreamDeltaEvent) => void;

export function isOled(theme?: string): boolean {
  return theme === "oled" || theme === "dark";
}

export type ToastInput = Omit<ToastItem, "id">;

export interface AppStore {
  state: CoreAppState;
  navigate: (page: NavPage) => void;
  refreshAll: () => Promise<void>;
  updateUi: (patch: Partial<UiSettings>) => Promise<void>;
  pushToast: (toast: ToastInput) => void;
  dismissToast: (id: number) => void;
  clearTaskHistory: () => void;
  setSelectedInstanceId: (id: string | null) => void;
  subscribeAiStream: (listener: AiStreamListener) => () => void;
  dismissCloseGuard: () => void;
  dismissL3: (id: string) => void;
  replyToAiFeedback: (id: string, decision: FeedbackDecision, items?: string[]) => Promise<boolean>;
  reconcilePendingApprovals: () => Promise<void>;
  stopRun: (id: string) => Promise<void>;
  dismissCrashAlert: () => void;
  openVersionTab: (instanceId: string, tabIndex: number, runId?: string) => void;
  openVersionAssistant: (instanceId: string) => void;
  consumeAssistantTarget: (nonce: number) => void;
  openCrashRepairInAssistant: (request: Omit<PendingRepairRequest, "nonce">) => void;
  clearPendingRepairRequest: () => void;
}

export type AppActions = Omit<AppStore, "state">;
