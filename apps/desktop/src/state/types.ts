/** 桌面导航、任务、运行日志与审批队列的共享状态。 */
import type {
  AccountList, AiStreamDeltaEvent, AppCapabilitiesEvent, AppConfig, DesktopAiFeedbackEvent,
  DesktopL3ApprovalEvent, DmcError, InstanceRecord, JavaRuntime, McProcessStateEvent, TaskProgressItem,
} from "@/api/types";

export type NavPage = "home" | "versions" | "downloads" | "assistant" | "settings";

export interface RunningInstance extends Omit<McProcessStateEvent, "state"> {
  state: "STARTING" | "RUNNING";
}

export const MAX_LOG_LINES = 5_000;

export interface LogRingBuffer {
  readonly lines: readonly string[];
  readonly seq: number;
  readonly droppedFrames: number;
}

export interface ToastItem {
  id: number;
  message: string;
  tone: "info" | "success" | "error";
  error?: DmcError;
}

export interface PendingL3 extends DesktopL3ApprovalEvent {
  deadline: number;
}

export interface AppState {
  page: NavPage;
  initialized: boolean;
  config: AppConfig | null;
  accounts: AccountList;
  instances: InstanceRecord[];
  selectedInstanceId: string | null;
  java: JavaRuntime[];
  capabilities: AppCapabilitiesEvent;
  runningInstances: RunningInstance[];
  tasks: ReadonlyMap<string, TaskProgressItem>;
  logsByRun: ReadonlyMap<string, LogRingBuffer>;
  pendingL3: PendingL3[];
  pendingAiFeedback: ReadonlyMap<string, DesktopAiFeedbackEvent>;
  toasts: ToastItem[];
}

export type AiStreamListener = (event: AiStreamDeltaEvent) => void;

export function isOled(theme?: string): boolean {
  return theme === "oled" || theme === "dark";
}
