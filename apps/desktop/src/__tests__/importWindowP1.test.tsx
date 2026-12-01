//! Keep dropped-pack review tied to a fresh ticket and test per-run native window policies.
import { act, useLayoutEffect, useRef } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { mockInstances } from "@/api/mockData";
import type { LaunchHandle, McProcessStateEvent } from "@/api/types";
import {
  handleDroppedModpack, setManualPackPath, startModpackImport, useModpackImportState,
} from "@/pages/downloads/importTracker";
import { launchGame, observeLaunchStage } from "@/pages/versions/runHistory";
import { createAppStateStore } from "@/state/appSelector";
import { resetLauncherPrefs, updateLauncherPrefs } from "@/state/launcherPrefs";
import { createLiveStreamsHub } from "@/state/liveStreams";
import { useRunLifecycle } from "@/state/useRunLifecycle";
import { deferred } from "./wave1bDom";

const { call, inspect, importDrop, win } = vi.hoisted(() => ({
  call: vi.fn(), inspect: vi.fn(), importDrop: vi.fn(),
  win: { hide: vi.fn(), show: vi.fn(), minimize: vi.fn(), unminimize: vi.fn(), setFocus: vi.fn() },
}));
vi.mock("@/api/dmc", async (original) => ({
  ...await original<typeof import("@/api/dmc")>(), dmcCall: call, isTauriRuntime: () => true,
  inspectDroppedModpack: inspect, importDroppedModpack: importDrop,
}));
vi.mock("@tauri-apps/api/window", () => ({ getCurrentWindow: () => win }));

let host: HTMLDivElement;
let root: Root;

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  host = document.createElement("div");
  root = createRoot(host);
  call.mockReset().mockResolvedValue({});
  inspect.mockReset().mockResolvedValue({ name: "Preview pack" });
  importDrop.mockReset();
  for (const fn of Object.values(win)) fn.mockReset().mockResolvedValue(undefined);
  resetLauncherPrefs();
  setManualPackPath("");
});

afterEach(() => {
  act(() => root.unmount());
  resetLauncherPrefs();
  localStorage.clear();
  vi.unstubAllGlobals();
});

it.each(["APPROVAL_DENIED", "APPROVAL_TIMEOUT", "CANCELLED", "NOT_FOUND"])(
  "P1-32 requires a fresh preview after a native dropped import returns %s", async (code) => {
    function Probe() {
      const state = useModpackImportState();
      return <output>{JSON.stringify(state)}</output>;
    }
    const state = () => JSON.parse(host.textContent ?? "{}");
    const path = "/test/pack.mrpack";
    const hooks = { onSuccess: vi.fn(), onToast: vi.fn() };
    importDrop.mockRejectedValueOnce({ code, message: "native error", retryable: false });
    await act(() => root.render(<Probe />));
    await act(() => handleDroppedModpack(path, hooks));
    expect(state()).toMatchObject({ fromOsDrop: true, preview: null, active: null, inspectError: expect.stringMatching(/重新拖入/) });
    await act(() => startModpackImport(hooks));
    expect(importDrop).toHaveBeenCalledOnce();
    expect(call).not.toHaveBeenCalled();
    expect(inspect).toHaveBeenCalledOnce();

    importDrop.mockResolvedValueOnce({
      instance_id: "imported", name: "Preview pack", downloaded_pack_files: 1, downloaded_core_files: 1, extracted_files: 1,
    });
    await act(() => handleDroppedModpack(path, hooks));
    expect(inspect).toHaveBeenCalledTimes(2);
    expect(importDrop).toHaveBeenCalledTimes(2);
    expect(hooks.onSuccess).toHaveBeenCalledOnce();
  },
);

function launchFixture(policy: "keep" | "minimize" | "hide" | undefined, launcherBehavior?: "keep" | "hide") {
  const instance = {
    ...mockInstances[0], id: crypto.randomUUID(),
    runtime: { ...mockInstances[0].runtime, launcher_behavior: launcherBehavior, after_launch: policy },
  };
  const id = instance.id;
  const runId = `run_${id}`;
  const handle: LaunchHandle = { run_id: runId, instance_id: id, started_at: 20, pid: 1, log_file: "" };
  return {
    instance, handle,
    ready: () => observeLaunchStage({ instance_id: id, run_id: runId, stage: "window_ready", progress: 100, label_zh: "ready" }),
    exited: (code: number): McProcessStateEvent => ({ instance_id: id, run_id: runId, state: "EXITED", exit_code: code }),
  };
}

function mountLifecycle() {
  const store = createAppStateStore();
  const hub = createLiveStreamsHub();
  let receive!: (event: McProcessStateEvent) => void;
  function Probe() {
    const { handleProcess } = useRunLifecycle(store, hub, useRef(true));
    useLayoutEffect(() => { receive = handleProcess; }, [handleProcess]);
    return null;
  }
  act(() => root.render(<Probe />));
  return (event: McProcessStateEvent) => receive(event);
}

it.each([0, 1])("P1-34 hides only once the game is ready and restores on exit code %s", async (exitCode) => {
  const fixture = launchFixture("hide", "keep");
  const start = deferred<LaunchHandle>();
  const onProcess = mountLifecycle();
  call.mockImplementation(async (command: string) => command === "mc.launch" ? start.promise : {});
  updateLauncherPrefs({ afterLaunch: "minimize" });
  const pending = launchGame(fixture.instance);
  updateLauncherPrefs({ afterLaunch: "keep" });
  fixture.ready(); // Handle window_ready before the launch IPC response.
  expect(win.hide).not.toHaveBeenCalled();
  start.resolve(fixture.handle);
  await pending;
  await vi.waitFor(() => expect(win.hide).toHaveBeenCalledOnce());
  expect(win.minimize).not.toHaveBeenCalled();
  await act(() => onProcess(fixture.exited(exitCode)));
  await vi.waitFor(() => expect(win.setFocus).toHaveBeenCalledOnce());
  expect(win.show).toHaveBeenCalledOnce();
  expect(win.show.mock.invocationCallOrder[0]).toBeLessThan(win.setFocus.mock.invocationCallOrder[0]);
});

it.each([["minimize", "keep"], [undefined, "minimize"]] as const)(
  "P1-34 applies minimize from launch-time version policy %s and global preference %s",
  async (override, global) => {
    const fixture = launchFixture(override);
    const onProcess = mountLifecycle();
    updateLauncherPrefs({ afterLaunch: global });
    call.mockResolvedValue(fixture.handle);
    await launchGame(fixture.instance);
    updateLauncherPrefs({ afterLaunch: "hide" });
    fixture.ready();
    await vi.waitFor(() => expect(win.minimize).toHaveBeenCalledOnce());
    expect(win.hide).not.toHaveBeenCalled();
    await act(() => onProcess(fixture.exited(0)));
    expect(win.show).not.toHaveBeenCalled();
  },
);

it("P1-34 avoids hiding after an early game exit and falls back when native hide is denied", async () => {
  const onProcess = mountLifecycle();
  const early = launchFixture("hide");
  const start = deferred<LaunchHandle>();
  call.mockReturnValueOnce(start.promise);
  const pending = launchGame(early.instance);
  early.ready();
  await act(() => onProcess(early.exited(0)));
  start.resolve(early.handle);
  await pending;
  await vi.dynamicImportSettled();
  expect(win.hide).not.toHaveBeenCalled();

  const denied = launchFixture(undefined, "hide");
  call.mockResolvedValueOnce(denied.handle);
  win.hide.mockRejectedValueOnce(new Error("window hide denied"));
  await launchGame(denied.instance);
  denied.ready();
  await vi.waitFor(() => expect(win.minimize).toHaveBeenCalledOnce());
  await act(() => onProcess(denied.exited(0)));
  await vi.waitFor(() => expect(win.setFocus).toHaveBeenCalledOnce());
  expect(win.show).not.toHaveBeenCalled();
});
