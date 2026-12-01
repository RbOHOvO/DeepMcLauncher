/** 版本运行记录、离线诊断请求与桌面孵化后的窗口切换。 */
import { dmcCall, isTauriRuntime } from "@/api/dmc";
import type { CrashReport, InstanceRecord, LaunchHandle, McLaunchStageEvent, RunState } from "@/api/types";
import { cmdKey, fetchCached } from "@/state/dataCache";
import { getLauncherPrefs, type AfterLaunchAction } from "@/state/launcherPrefs";

export function launchStatus(instance: InstanceRecord): string {
  return instance.runtime.java_mode === "custom" || instance.runtime.extra_jvm_args.length
    ? "等待桌面 L3 审批…" : "正在启动游戏…";
}

export interface RunHistoryEntry {
  runId: string;
  startedAt: number;
  exitCode?: number | null;
  finishedAt?: number;
}

export interface RunLogResult {
  lines: string[];
  state?: RunState | null;
  exit_code?: number | null;
}

const historyKey = (id: string) => `deepminecraft.runs.v1.${id}`;
const unsavedHistory = new Map<string, RunHistoryEntry[]>();
const clock = new Intl.DateTimeFormat("zh-CN", { hour: "2-digit", minute: "2-digit", hourCycle: "h23" });
const ulidAlphabet = "0123456789ABCDEFGHJKMNPQRSTVWXYZ";

function legacyRunTime(runId: string): number {
  const match = /^run_([0-7][0-9A-HJKMNP-TV-Z]{9})[0-9A-HJKMNP-TV-Z]{16}$/i.exec(runId);
  return match ? Array.from(match[1].toUpperCase()).reduce((ms, digit) => ms * 32 + ulidAlphabet.indexOf(digit), 0) : 0;
}

export function recentRuns(instanceId: string): RunHistoryEntry[] {
  const unsaved = unsavedHistory.get(instanceId);
  if (unsaved) return unsaved;
  try {
    const value: unknown = JSON.parse(localStorage.getItem(historyKey(instanceId)) ?? "[]");
    if (!Array.isArray(value)) return [];
    return value.flatMap((entry): RunHistoryEntry[] => {
      if (typeof entry === "string") return entry ? [{ runId: entry, startedAt: legacyRunTime(entry) }] : [];
      if (!entry || typeof entry.runId !== "string" || !entry.runId) return [];
      return [{
        runId: entry.runId,
        startedAt: Number.isFinite(entry.startedAt) ? entry.startedAt : 0,
        exitCode: entry.exitCode === null || Number.isInteger(entry.exitCode) ? entry.exitCode : undefined,
        finishedAt: Number.isFinite(entry.finishedAt) ? entry.finishedAt : undefined,
      }];
    }).slice(0, 32);
  } catch {
    return [];
  }
}

export function recentRunIds(instanceId: string): string[] {
  return recentRuns(instanceId).map(({ runId }) => runId);
}

function saveRun(instanceId: string, entries: RunHistoryEntry[], index: number, entry: RunHistoryEntry) {
  if (index === -1) entries.unshift(entry);
  else entries[index] = entry;
  const limited = entries.slice(0, 32);
  try {
    localStorage.setItem(historyKey(instanceId), JSON.stringify(limited));
    unsavedHistory.delete(instanceId);
  } catch {
    unsavedHistory.set(instanceId, limited);
  }
}

export function recordRunStart(instanceId: string, runId: string, startedAt?: number) {
  const entries = [...recentRuns(instanceId)];
  const index = entries.findIndex((entry) => entry.runId === runId);
  if (entries[index]?.startedAt && !startedAt) return;
  saveRun(instanceId, entries, index, {
    ...entries[index], runId, startedAt: startedAt || entries[index]?.startedAt || Date.now(),
  });
}

export function recordRunExit(instanceId: string, runId: string, exitCode?: number | null): boolean {
  const entries = [...recentRuns(instanceId)];
  const index = entries.findIndex((entry) => entry.runId === runId);
  const previous = entries[index];
  if (previous?.finishedAt) return false;
  saveRun(instanceId, entries, index, {
    runId, startedAt: previous?.startedAt ?? 0, exitCode, finishedAt: Date.now(),
  });
  return true;
}

export function formatRunLabel(entry: RunHistoryEntry, index: number, isLive: boolean): string {
  const time = entry.startedAt || entry.finishedAt;
  let status = isLive ? "运行中" : "状态未知";
  if (!isLive && entry.finishedAt) {
    if (entry.exitCode === 0) status = "正常退出";
    else if (entry.exitCode === undefined) status = "已停止";
    else status = entry.exitCode === null ? "异常退出" : `异常退出(${entry.exitCode})`;
  }
  return [index === 0 ? "最近一次" : "", time ? clock.format(time) : `记录 ${index + 1}（时间未知）`, status]
    .filter(Boolean).join(" · ");
}

export function analyzeRunCrash(instanceId: string, runId?: string, exitCode?: number | null, force = false) {
  const params = { instance_id: instanceId, run_id: runId, exit_code: exitCode ?? undefined };
  return fetchCached(cmdKey("crash.analyze", params),
    () => dmcCall<CrashReport>("crash.analyze", params), { force });
}

const launching = new Map<string, { count: number; stage?: McLaunchStageEvent }>();
const launchFailureListeners = new Set<(stage: McLaunchStageEvent) => void>();
const earlyReady = new Map<string, string>();
const pendingWindowActions = new Map<string, AfterLaunchAction>();
const hiddenRuns = new Map<string, "hidden" | "minimized">();
let windowActions = Promise.resolve();

function queueWindowAction(action: () => Promise<void>) {
  windowActions = windowActions.then(action).catch(() => {});
}

function applyReadyWindowAction(runId: string) {
  if (!pendingWindowActions.has(runId)) return;
  queueWindowAction(async () => {
    const { getCurrentWindow } = await import("@tauri-apps/api/window");
    const action = pendingWindowActions.get(runId);
    pendingWindowActions.delete(runId);
    if (!action || action === "keep") return;
    const appWindow = getCurrentWindow();
    if (action === "minimize") {
      await appWindow.minimize();
      return;
    }
    // Track before awaiting native IPC so an exit during hide queues a restore.
    hiddenRuns.set(runId, "hidden");
    try {
      await appWindow.hide();
    } catch {
      if (hiddenRuns.has(runId)) {
        hiddenRuns.set(runId, "minimized");
        await appWindow.minimize();
      }
    }
  });
}

export function hasLocalLaunch(instanceId: string): boolean {
  return launching.has(instanceId);
}

export function observeLaunchStage(stage: McLaunchStageEvent): boolean {
  const { instance_id, run_id } = stage;
  if (run_id && recentRuns(instance_id).some((entry) => entry.runId === run_id && entry.finishedAt)) return false;
  const pending = launching.get(instance_id);
  if (pending && !stage.failed && stage.stage !== "failed" && stage.stage !== "cancelled") pending.stage = stage;
  if (!stage.failed && stage.stage === "window_ready" && run_id && isTauriRuntime()) {
    if (pending) earlyReady.set(run_id, instance_id);
    applyReadyWindowAction(run_id);
  }
  return true;
}

export function subscribeLaunchFailures(listener: (stage: McLaunchStageEvent) => void) {
  launchFailureListeners.add(listener);
  return () => { launchFailureListeners.delete(listener); };
}

export function finishLaunchWindow(runId: string): boolean {
  pendingWindowActions.delete(runId);
  earlyReady.delete(runId);
  const hidden = hiddenRuns.get(runId);
  if (!hidden) return false;
  hiddenRuns.delete(runId);
  restoreLauncherWindow(hidden === "hidden");
  return true;
}

export function restoreLauncherWindow(show = false) {
  if (!isTauriRuntime()) return;
  queueWindowAction(async () => {
    const { getCurrentWindow } = await import("@tauri-apps/api/window");
    const appWindow = getCurrentWindow();
    if (show) await appWindow.show().catch(() => {});
    await appWindow.unminimize().catch(() => {});
    await appWindow.setFocus();
  });
}

export async function launchGame(
  instance: InstanceRecord,
  options?: { quickPlaySingleplayer?: string },
): Promise<void> {
  const { id: instanceId, runtime } = instance;
  const afterLaunch = runtime.after_launch ?? runtime.launcher_behavior ?? getLauncherPrefs().afterLaunch;
  const params: Record<string, unknown> = { instance_id: instanceId };
  if (options?.quickPlaySingleplayer?.trim()) params.quick_play_singleplayer = options.quickPlaySingleplayer.trim();
  const pending = launching.get(instanceId) ?? { count: 0 };
  pending.count++;
  launching.set(instanceId, pending);
  try {
    const { run_id, started_at } = await dmcCall<LaunchHandle>("mc.launch", params);
    recordRunStart(instanceId, run_id, started_at * 1000);
    if (afterLaunch !== "keep" && isTauriRuntime()
      && !recentRuns(instanceId).some((entry) => entry.runId === run_id && entry.finishedAt)) {
      pendingWindowActions.set(run_id, afterLaunch);
      if (earlyReady.delete(run_id)) applyReadyWindowAction(run_id);
    }
  } catch (failure) {
    if (pending.count === 1 && pending.stage) {
      for (const listener of launchFailureListeners) listener(pending.stage);
    }
    throw failure;
  } finally {
    if (--pending.count === 0) {
      launching.delete(instanceId);
      for (const [runId, target] of earlyReady) if (target === instanceId) earlyReady.delete(runId);
    }
  }
}
