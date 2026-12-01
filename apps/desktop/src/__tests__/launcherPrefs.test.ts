//! 覆盖启动器偏好跨加载持久化、损坏数据恢复及 React 订阅。
import { act, createElement } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { DEFAULT_LAUNCHER_PREFS, resetLauncherPrefs, resetWorkbenchPrefs, updateLauncherPrefs, useLauncherPrefs } from "@/state/launcherPrefs";

const storageKey = "dmc.launcher.prefs.v1";

async function reloadPrefs() {
  vi.resetModules();
  return (await import("@/state/launcherPrefs")).getLauncherPrefs();
}

beforeEach(() => {
  localStorage.clear();
  resetLauncherPrefs();
});

afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  localStorage.clear();
});

describe("launcher preferences", () => {
  it("starts with telemetry disabled on an empty profile", async () => {
    expect(await reloadPrefs()).toEqual({
      defaultMode: "default", sendKey: "enter", expandThinking: false,
      devTelemetry: false, defaultMemoryMb: 0, afterLaunch: "keep",
    });
  });

  it("persists successive partial updates across reload and removes the saved override on reset", async () => {
    updateLauncherPrefs({ defaultMode: "plan", defaultMemoryMb: 6144 });
    updateLauncherPrefs({ sendKey: "mod_enter", devTelemetry: true });
    expect(await reloadPrefs()).toEqual({
      ...DEFAULT_LAUNCHER_PREFS, defaultMode: "plan", defaultMemoryMb: 6144, sendKey: "mod_enter", devTelemetry: true,
    });
    resetLauncherPrefs();
    expect(localStorage.getItem(storageKey)).toBeNull();
    expect(await reloadPrefs()).toEqual(DEFAULT_LAUNCHER_PREFS);
  });

  it.each(["{", "null", "[]", "42"])("restores defaults from malformed or non-object data %s", async (raw) => {
    localStorage.setItem(storageKey, raw);
    expect(await reloadPrefs()).toEqual(DEFAULT_LAUNCHER_PREFS);
  });

  it("recovers invalid fields while retaining recognized choices", async () => {
    localStorage.setItem(storageKey, JSON.stringify({
      defaultMode: "unknown", sendKey: "mod_enter", defaultMemoryMb: 1025,
      devTelemetry: "true", expandThinking: 1, afterLaunch: "minimize", obsoleteFlag: true,
    }));
    expect(await reloadPrefs()).toEqual({ ...DEFAULT_LAUNCHER_PREFS, sendKey: "mod_enter", afterLaunch: "minimize" });
  });

  it("publishes in-memory changes to subscribers even if browser storage rejects writes", async () => {
    vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
    vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => { throw new Error("Storage unavailable"); });
    function Observer() {
      return useLauncherPrefs().devTelemetry ? "enabled" : "disabled";
    }
    const element = document.createElement("div");
    const root = createRoot(element);
    try {
      await act(() => root.render(createElement(Observer)));
      expect(element.textContent).toBe("disabled");
      await act(() => { updateLauncherPrefs({ devTelemetry: true }); });
      expect(element.textContent).toBe("enabled");
      await act(() => { resetLauncherPrefs(); });
      expect(element.textContent).toBe("disabled");
    } finally {
      await act(() => root.unmount());
    }
  });
});

it("P1-33 resets only the three workbench controls and persists the other launcher prefs", async () => {
  const unrelated = { defaultMemoryMb: 8192, afterLaunch: "hide", devTelemetry: true } as const;
  updateLauncherPrefs({
    defaultMode: "plan", sendKey: "mod_enter", expandThinking: true, ...unrelated,
  });
  expect(resetWorkbenchPrefs()).toEqual({ ...DEFAULT_LAUNCHER_PREFS, ...unrelated });
  expect(await reloadPrefs()).toEqual({ ...DEFAULT_LAUNCHER_PREFS, ...unrelated });
});
