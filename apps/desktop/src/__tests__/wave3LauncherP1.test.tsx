//! 通过桌面订阅和首页控件验证权威快照、事件竞态与正式运行隔离。
import { act, StrictMode } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import * as api from "@/api/dmc";
import { mockInstances } from "@/api/mockData";
import { config } from "@/api/mockConfig";
import type {
  ActiveRunRecord, ActiveTasksSnapshot, DesktopL3ApprovalEvent, DmcEventEnvelope, TaskProgressItem,
} from "@/api/types";
import { HomeDock } from "@/components/HomeDock";
import { HomeRunRail } from "@/components/HomeRunRail";
import { recentRuns } from "@/pages/versions/runHistory";
import { cmdKey, peekCached, setCached } from "@/state/dataCache";
import { AppProvider, useAppStore, useInstallingTaskInstanceIds, useLiveTasks, useRunLogBuffer } from "@/state/store";
import type { AppStore } from "@/state/types";
import { button, deferred } from "./wave1bDom";

const world = mockInstances[0];
const capabilities = { features: { ai_workbench: true }, ui_slots: [] };
const emptyTasks: ActiveTasksSnapshot = { tasks: [], installing_instances: [] };
const snapshotRun = (run_id: string, extra?: Partial<ActiveRunRecord>): ActiveRunRecord => ({
  run_id, instance_id: world.id, state: "RUNNING", is_clone: false,
  pid: 42108, started_at: 1234, updated_at: 1235, stopped_by_user: false, ...extra,
});
const task = (task_id: string, instance_id: string, status = "running"): TaskProgressItem => ({
  task_id, instance_id, status, label: "mc.install_instance",
  total_files: 2, completed_files: 1, total_bytes: 20, completed_bytes: 10, speed_bytes_per_sec: 5,
});
const l3 = (request_id: string): DesktopL3ApprovalEvent => ({
  request_id, channel: "desktop", command: "instance.delete", target_summary: "版本 A",
  risk_summary: "删除文件", fixed_timeout_secs: 60,
});

let host: HTMLDivElement;
let root: Root;
let view: AppStore;
let taskIds: string[];
let installing: string[];
let cloneLog: ReturnType<typeof useRunLogBuffer>;
let runs: Promise<ActiveRunRecord[]>;
let tasks: Promise<ActiveTasksSnapshot>;
let currentConfig: typeof config;
let inventory: typeof mockInstances;
let startupJava: Promise<unknown[]>;
let connectionNumber: number;
let connectionsToFail: number;
const unlisten = vi.fn();

function Probe() {
  view = useAppStore();
  taskIds = [...useLiveTasks().tasks.keys()];
  installing = [...useInstallingTaskInstanceIds()];
  cloneLog = useRunLogBuffer("clone-run");
  return <>
    <HomeDock active inert={false} instance={world} position={0} />
    <HomeRunRail />
  </>;
}

function emit(event: DmcEventEnvelope) {
  vi.mocked(api.subscribeDmcEvents).mock.calls.at(-1)?.[0](event);
}

async function mount() {
  await act(() => root.render(<StrictMode><AppProvider><Probe /></AppProvider></StrictMode>));
}

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  host = document.createElement("div");
  root = createRoot(host);
  document.body.append(host);
  connectionNumber = 0;
  connectionsToFail = 0;
  unlisten.mockClear();
  runs = Promise.resolve([]);
  tasks = Promise.resolve(emptyTasks);
  startupJava = Promise.resolve([]);
  currentConfig = structuredClone(config);
  inventory = [world];
  vi.spyOn(api, "subscribeDmcEvents").mockImplementation(async () => {
    if (++connectionNumber <= connectionsToFail) throw new Error("transient listener error");
    return unlisten;
  });
  vi.spyOn(api, "fetchPendingApprovals").mockResolvedValue({ l3: [], ai_feedback: [] });
  vi.spyOn(api, "dmcCall").mockImplementation(async (command) => {
    switch (command) {
      case "app.status": return capabilities;
      case "config.get": return currentConfig;
      case "instance.list": return inventory;
      case "auth.list": return { accounts: [], default_account_id: null };
      case "java.list": return startupJava;
      case "mc.list_active_runs": return runs;
      case "tasks.list_active": return tasks;
      case "mc.stop": return null;
      default: throw new Error(command);
    }
  });
});

afterEach(async () => {
  await act(() => root.unmount());
  host.remove();
  localStorage.clear();
  vi.useRealTimers();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

it("FE P1-01 keeps approvals that arrive during slow hydration and never resurrects a dismissed prompt", async () => {
  const slow = deferred<unknown[]>();
  startupJava = slow.promise;
  vi.mocked(api.fetchPendingApprovals).mockResolvedValue({ l3: [l3("old")], ai_feedback: [] });
  await mount();
  expect(view.state.initialized).toBe(false);
  expect(view.state.pendingL3.map((item) => item.request_id)).toEqual(["old"]);
  await act(() => {
    emit({ topic: "desktop.l3_approval_requested", payload: l3("live") });
    view.dismissL3("old");
    slow.resolve([]);
  });
  expect(view.state.initialized).toBe(true);
  expect(view.state.pendingL3.map((item) => item.request_id)).toEqual(["live"]);
});

it("FE P1-02 recovers RUN rail and stop controls at startup and merges newer process events during lag", async () => {
  runs = Promise.resolve([snapshotRun("on-reload")]);
  await mount();
  expect(host.querySelector('[data-run-id="on-reload"]')).toBeTruthy();
  await act(() => host.querySelector<HTMLButtonElement>('[data-run-id="on-reload"] button')!.click());
  await act(() => button(host, "停止").click());
  expect(api.dmcCall).toHaveBeenCalledWith("mc.stop", { run_id: "on-reload" });
  const slow = deferred<ActiveRunRecord[]>();
  runs = slow.promise;
  await act(() => {
    emit({ topic: "app.capabilities", payload: { ...capabilities, dropped_frames: 3 } });
    emit({ topic: "mc.process_state", payload: { ...snapshotRun("on-reload"), state: "EXITED", stop_reason: "user_stop" } });
    emit({ topic: "mc.process_state", payload: snapshotRun("during-query") });
  });
  await act(() => slow.resolve([snapshotRun("on-reload"), snapshotRun("missed-start")]));
  expect(view.state.runningInstances.map(({ run_id }) => run_id)).toEqual(["missed-start", "during-query"]);
  expect(host.querySelector('[data-run-id="missed-start"] button')).toBeTruthy();
});

it("FE P1-03 retires dropped install tasks and retains a newer task while replacing installing versions", async () => {
  tasks = Promise.resolve({ tasks: [task("lost-terminal", world.id)], installing_instances: ["resolving"] });
  await mount();
  expect(taskIds).toEqual(["lost-terminal"]);
  expect(installing).toEqual(["resolving", world.id]);
  const slow = deferred<ActiveTasksSnapshot>();
  tasks = slow.promise;
  await act(() => {
    emit({ topic: "app.capabilities", payload: { ...capabilities, state_loss: true } });
    emit({ topic: "task.progress_batch", payload: { dropped_frames: 0, tasks: [
      task("new-live", "new-version"), task("finishes-during-snapshot", "newly-finished", "completed"),
    ] } });
  });
  await act(() => slow.resolve({
    tasks: [task("finishes-during-snapshot", "newly-finished")], installing_instances: ["newly-finished"],
  }));
  expect(taskIds).toEqual(["new-live"]);
  expect(installing).toEqual(["new-version"]);
  expect(host.textContent).not.toContain("正在安装…");
});

it("FE P1-04 retries with backoff, reconciles all domains on reconnect and cancels retry on unmount", async () => {
  vi.useFakeTimers();
  connectionsToFail = 2;
  await mount();
  expect(connectionNumber).toBe(1);
  await act(() => vi.advanceTimersByTimeAsync(250));
  expect(connectionNumber).toBe(2);
  await act(() => vi.advanceTimersByTimeAsync(499));
  expect(connectionNumber).toBe(2);
  vi.mocked(api.dmcCall).mockClear();
  vi.mocked(api.fetchPendingApprovals).mockResolvedValue({ l3: [l3("reconnected")], ai_feedback: [] });
  currentConfig.mirrors.bmclapi.enabled = false;
  runs = Promise.resolve([snapshotRun("connected")]);
  tasks = Promise.resolve({ tasks: [task("connected-task", world.id)], installing_instances: [world.id] });
  await act(() => vi.advanceTimersByTimeAsync(1));
  expect(connectionNumber).toBe(3);
  expect(view.state.pendingL3[0]?.request_id).toBe("reconnected");
  expect(view.state.runningInstances[0]?.run_id).toBe("connected");
  expect(taskIds).toEqual(["connected-task"]);
  for (const command of ["config.get", "instance.list", "mc.list_active_runs", "tasks.list_active"]) {
    expect(api.dmcCall).toHaveBeenCalledWith(command);
  }
  await act(() => root.render(null));
  expect(unlisten).toHaveBeenCalledTimes(1);
  connectionsToFail = 10;
  await mount();
  expect(connectionNumber).toBe(4);
  await act(() => root.render(null));
  await act(() => vi.advanceTimersByTimeAsync(5000));
  expect(connectionNumber).toBe(4);
});

it("FE P1-05 isolates clone snapshots, process events and log batches from the formal version", async () => {
  const fingerprint = { clone_id: "trial", run_id: "clone-run", instance_id: world.id };
  runs = Promise.resolve([snapshotRun("clone-run", { is_clone: true, clone_id: "trial" })]);
  await mount();
  await act(() => {
    emit({ topic: "mc.process_state", payload: { ...fingerprint, state: "RUNNING" } });
    emit({ topic: "mc.log_batch", payload: { ...fingerprint, seq: 1, dropped_frames: 0, lines: ["clone log"] } });
    emit({ topic: "mc.process_state", payload: { ...fingerprint, state: "EXITED", exit_code: 1 } });
  });
  expect(view.state.runningInstances).toEqual([]);
  expect(cloneLog).toBeUndefined();
  expect(recentRuns(world.id)).toEqual([]);
  expect(view.state.crashAlert).toBeNull();
  expect(api.dmcCall).not.toHaveBeenCalledWith("crash.analyze", expect.anything());
});

it("FE P1-06 clears the pre-spawn run and launch bar without opening crash diagnosis", async () => {
  await mount();
  const identity = { run_id: "pre-spawn", instance_id: world.id };
  await act(() => {
    emit({ topic: "mc.process_state", payload: { ...identity, state: "STARTING" } });
    emit({ topic: "mc.launch_stage", payload: { ...identity, stage: "natives", progress: 68, label_zh: "正在准备" } });
  });
  expect(host.querySelector('[role="progressbar"]')).toBeTruthy();
  await act(() => emit({ topic: "mc.process_state", payload: {
    ...identity, state: "EXITED", stop_reason: "cancelled_before_spawn",
  } }));
  expect(view.state.runningInstances).toEqual([]);
  expect(host.querySelector('[role="progressbar"]')).toBeNull();
  expect(view.state.crashAlert).toBeNull();
  expect(api.dmcCall).not.toHaveBeenCalledWith("crash.analyze", expect.anything());
});

it.each([
  { stage: "failed" as const },
  { stage: "java" as const, failed: true },
  { stage: "cancelled" as const },
])("FE P1-07 clears a CLI launch bar on terminal event %j", async (terminal) => {
  await mount();
  const stage = { instance_id: world.id, stage: "auth" as const, label_zh: "检查账号", progress: 15 };
  await act(() => emit({ topic: "mc.launch_stage", payload: stage }));
  expect(host.querySelector('[role="progressbar"]')).toBeTruthy();
  await act(() => emit({ topic: "mc.launch_stage", payload: { ...stage, ...terminal } }));
  expect(host.querySelector('[role="progressbar"]')).toBeNull();
  expect(view.state.toasts.some((item) => item.message === "游戏启动未完成。")).toBe(terminal.stage !== "cancelled");
});

it("FE P1-08 trusts an external user_stop even with a nonzero exit code", async () => {
  runs = Promise.resolve([snapshotRun("cli-stop")]);
  await mount();
  await act(() => emit({ topic: "mc.process_state", payload: {
    run_id: "cli-stop", instance_id: world.id, state: "EXITED", exit_code: 143, stop_reason: "user_stop",
  } }));
  expect(view.state.runningInstances).toEqual([]);
  expect(view.state.crashAlert).toBeNull();
  expect(recentRuns(world.id)[0]?.exitCode).toBeUndefined();
  expect(api.dmcCall).not.toHaveBeenCalledWith("crash.analyze", expect.anything());
});

it("FE P1-09 refreshes CLI inventory and mirrors while startup is slow and invalidates download caches", async () => {
  const slow = deferred<unknown[]>();
  startupJava = slow.promise;
  await mount();
  inventory = [{ ...world, name: "从 CLI 重命名", mutation_rev: world.mutation_rev + 1 }];
  await act(() => emit({ topic: "instance.inventory_changed", payload: { instance_id: world.id, change: "updated" } }));
  expect(view.state.instances[0]?.name).toBe("从 CLI 重命名");
  const keys = ["mc.list_versions", "mc.list_loader_versions", "content.search"].map((command) => cmdKey(command));
  keys.forEach((key) => setCached(key, "stale"));
  currentConfig = { ...currentConfig, mirrors: {
    ...currentConfig.mirrors, bmclapi: { ...currentConfig.mirrors.bmclapi, enabled: false },
  } };
  await act(() => emit({ topic: "config.changed", payload: {} }));
  expect(view.state.config?.mirrors.bmclapi.enabled).toBe(false);
  expect(keys.map((key) => peekCached(key))).toEqual([undefined, undefined, undefined]);
  keys.forEach((key) => setCached(key, "stale again"));
  await act(() => emit({ topic: "app.capabilities", payload: { ...capabilities, features: { ai_workbench: false } } }));
  expect(keys.map((key) => peekCached(key))).toEqual([undefined, undefined, undefined]);
  await act(() => slow.resolve([]));
  expect(view.state.instances[0]?.name).toBe("从 CLI 重命名");
  expect(view.state.config?.mirrors.bmclapi.enabled).toBe(false);
  expect(view.state.capabilities.features.ai_workbench).toBe(false);
});
