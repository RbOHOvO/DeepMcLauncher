/** 启动器与助手工作台的精简偏好持久化（响应式订阅，修改即时同步）。 */
import { useSyncExternalStore } from "react";
import type { HarnessMode } from "@/pages/assistant/sessionTypes";

export type SendKeyMode = "enter" | "mod_enter";
export type AfterLaunchAction = "keep" | "minimize" | "hide";

export interface LauncherPrefs {
  defaultMode: HarnessMode;
  sendKey: SendKeyMode;
  expandThinking: boolean;
  devTelemetry: boolean;
  defaultMemoryMb: 0 | 2048 | 4096 | 6144 | 8192 | 12288;
  afterLaunch: AfterLaunchAction;
}

export const DEFAULT_LAUNCHER_PREFS: LauncherPrefs = {
  defaultMode: "default",
  sendKey: "enter",
  expandThinking: false,
  devTelemetry: false,
  defaultMemoryMb: 0,
  afterLaunch: "keep",
};

const STORAGE_KEY = "dmc.launcher.prefs.v1";
const listeners = new Set<() => void>();

function loadPrefs(): LauncherPrefs {
  try {
    const raw: unknown = JSON.parse(localStorage.getItem(STORAGE_KEY) ?? "{}");
    if (!raw || typeof raw !== "object") return DEFAULT_LAUNCHER_PREFS;
    const obj = raw as Record<string, unknown>;
    const mode = obj.defaultMode;
    const mem = Number(obj.defaultMemoryMb);
    return {
      defaultMode: mode === "plan" || mode === "auto_edit" ? mode : "default",
      sendKey: obj.sendKey === "mod_enter" ? "mod_enter" : "enter",
      expandThinking: obj.expandThinking === true,
      devTelemetry: obj.devTelemetry === true,
      defaultMemoryMb: mem === 0 || mem === 2048 || mem === 4096 || mem === 6144 || mem === 8192 || mem === 12288 ? mem : 0,
      afterLaunch: obj.afterLaunch === "minimize" || obj.afterLaunch === "hide" ? obj.afterLaunch : "keep",
    };
  } catch {
    return DEFAULT_LAUNCHER_PREFS;
  }
}

let current: LauncherPrefs = loadPrefs();

function emit() {
  for (const listener of listeners) listener();
}

export function getLauncherPrefs(): LauncherPrefs {
  return current;
}

export function updateLauncherPrefs(patch: Partial<LauncherPrefs>): LauncherPrefs {
  current = { ...current, ...patch };
  try { localStorage.setItem(STORAGE_KEY, JSON.stringify(current)); } catch { /* 保持内存态 */ }
  emit();
  return current;
}

export function resetWorkbenchPrefs(): LauncherPrefs {
  const { defaultMode, sendKey, expandThinking } = DEFAULT_LAUNCHER_PREFS;
  return updateLauncherPrefs({ defaultMode, sendKey, expandThinking });
}

export function resetLauncherPrefs(): LauncherPrefs {
  current = { ...DEFAULT_LAUNCHER_PREFS };
  try { localStorage.removeItem(STORAGE_KEY); } catch { /* 忽略 */ }
  emit();
  return current;
}

export function useLauncherPrefs(): LauncherPrefs {
  return useSyncExternalStore(
    (cb) => {
      listeners.add(cb);
      return () => { listeners.delete(cb); };
    },
    () => current,
  );
}
