//! Guard the UI commit boundaries for desktop events and keep-alive navigation.
import { act, Profiler } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import App from "@/App";
import * as api from "@/api/dmc";
import { mockInstances } from "@/api/mockData";
import { HomePoster } from "@/components/HomePoster";
import VersionsPage from "@/pages/versions/VersionsPage";
import { HomeDock } from "@/components/HomeDock";
import { ToastBar } from "@/components/ToastBar";
import { AppProvider, shallowEqual, useAppActions, useAppSelector } from "@/state/store";
import type { AppActions } from "@/state/types";

// Keep geometry and page-specific data loading outside the shell commit measurement.
vi.mock("@/components/HomePoster", async (original) => ({
  ...await original<typeof import("@/components/HomePoster")>(), HomePoster: vi.fn(() => null),
}));
vi.mock("@/pages/versions/VersionsPage", () => ({ default: vi.fn(() => <input />) }));
vi.mock("@/pages/downloads/DownloadsPage", () => ({ default: () => null }));

let host: HTMLDivElement;
let root: Root;
let actions: AppActions;
function Controls() {
  actions = useAppActions();
  return null;
}

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  // Exercise navigation even before hydration or idle prewarming has completed.
  vi.spyOn(api, "subscribeDmcEvents").mockReturnValue(new Promise(() => {}));
  vi.spyOn(api, "dmcCall").mockResolvedValue([]);
  host = document.createElement("div");
  root = createRoot(host);
});
afterEach(() => {
  act(() => root.unmount());
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

it("isolates toast and launch updates from navigation and each other", async () => {
  const commits = vi.fn();
  function Navigation() {
    const selected = useAppSelector((s) => ({ page: s.page, tick: s.pageTick }), shallowEqual);
    return selected.page;
  }
  const instance = mockInstances[0];
  await act(() => root.render(<AppProvider>
    <Controls />
    <Profiler id="nav" onRender={commits}><Navigation /></Profiler>
    <Profiler id="dock" onRender={commits}><HomeDock active instance={instance} position={0} inert={false} /></Profiler>
    <Profiler id="toast" onRender={commits}><ToastBar /></Profiler>
  </AppProvider>));
  commits.mockClear();
  act(() => actions.pushToast({ tone: "info", message: "已完成" }));
  act(() => actions.dismissToast(1));
  expect(commits.mock.calls.map(([id]) => id)).toEqual(["toast", "toast"]);

  commits.mockClear();
  const emit = vi.mocked(api.subscribeDmcEvents).mock.calls[0][0];
  for (const instance_id of ["unselected", instance.id]) {
    act(() => emit({ topic: "mc.launch_stage", payload: { instance_id, stage: "auth", progress: 25, label_zh: "验证账号" } }));
  }
  expect(commits.mock.calls.map(([id]) => id)).toEqual(["dock"]);
  expect(host.querySelector('[role="progressbar"]')?.getAttribute("aria-valuenow")).toBe("25");
});

it("commits the first visit and cross rotation together and preserves the hidden page", async () => {
  await act(() => root.render(<AppProvider><Controls /><App /></AppProvider>));
  const indicator = host.querySelector<HTMLElement>(".rail-indicator")!;
  const homeTop = indicator.style.top;
  // The poster stand-in is a direct, unmemoized child. Every shell render calls it.
  vi.mocked(HomePoster).mockClear();
  act(() => actions.navigate("versions"));
  expect(HomePoster).toHaveBeenCalledTimes(1);
  expect(host.querySelector("#sheet")?.getAttribute("data-page-tick")).toBe("true");
  expect(host.querySelector("#versions .cross.tick")).toBeTruthy();
  expect(host.querySelector(".rail-indicator")).toBe(indicator);
  const versionsCenter = Number.parseFloat(host.querySelector<HTMLElement>('[data-tab="versions"]')!.style.top);
  expect(indicator.style.top).toBe(`${versionsCenter - 18}px`);
  expect(indicator.style.top).not.toBe(homeTop);
  expect(indicator.style.transform).toBe("");
  // Simulate the first stylesheet load, retaining the synchronous shell assertion above.
  for (const link of document.head.querySelectorAll("link[data-workspace-style]")) link.dispatchEvent(new Event("load"));
  await act(() => vi.dynamicImportSettled());
  const input = host.querySelector<HTMLInputElement>("#versions.page-active input")!;
  input.value = "draft";
  act(() => actions.navigate("downloads"));
  expect(host.querySelector("#downloads .cross.tick")).toBeNull();
  for (const link of document.head.querySelectorAll("link[data-workspace-style]")) link.dispatchEvent(new Event("load"));
  await act(() => vi.dynamicImportSettled());
  const calls = vi.mocked(VersionsPage).mock.calls.length;
  act(() => actions.navigate("home"));
  expect(VersionsPage).toHaveBeenCalledTimes(calls);
  expect(host.querySelector("#versions")?.hasAttribute("inert")).toBe(true);
  act(() => actions.navigate("versions"));
  expect(host.querySelector("#versions.page-active input")).toBe(input);
  expect(input.value).toBe("draft");
});
