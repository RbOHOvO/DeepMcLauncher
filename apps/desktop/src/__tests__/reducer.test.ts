//! 验证启动与审批状态机，以及桌面事件溢出后的实际补查链路。
import { act, createElement } from "react";
import { createRoot } from "react-dom/client";
import { describe, expect, it, vi } from "vitest";
import * as api from "@/api/dmc";
import type { McLaunchStageEvent, McProcessStateEvent } from "@/api/types";
import { appReducer, initialState } from "@/state/reducer";
import { AppProvider, useAppStore } from "@/state/store";
import { selectLogView } from "@/state/logWindow";
import { MAX_LOG_LINES, type PendingL3 } from "@/state/types";

function pending(requestId: string, deadline: number): PendingL3 {
  return {
    request_id: requestId, deadline, channel: "desktop", command: "instance.delete",
    target_summary: "demo", risk_summary: "删除版本", fixed_timeout_secs: 60,
  };
}

describe("appReducer", () => {
  it("toggles the page tick only when navigation actually changes the page", () => {
    const navigate = (page: "assistant" | "versions") => ({ type: "navigate" as const, page });
    expect(appReducer(initialState, navigate("assistant"))).toMatchObject({ page: "assistant", pageTick: true });
    const intent = { instanceId: "one", tabIndex: 5, nonce: 1 };
    const versions = appReducer(initialState, { type: "openVersionTab", intent });
    expect(versions).toMatchObject({ page: "versions", pageTick: true, visitedPages: ["versions"] });
    expect(appReducer(versions, { type: "openVersionTab", intent }).pageTick).toBe(true);
    const enabled = appReducer(versions, { type: "capabilities", capabilities: {
      features: { ai_workbench: true }, ui_slots: [],
    } });
    const assistant = appReducer(enabled, { type: "repairRequest", request: {
      instanceId: "one", runId: "run", summaryZh: "", prompt: "", nonce: 2,
    } });
    expect(assistant).toMatchObject({ page: "assistant", pageTick: false, visitedPages: ["versions", "assistant"] });
    expect(appReducer(assistant, { type: "capabilities", capabilities: initialState.capabilities }))
      .toMatchObject({ page: "assistant", pageTick: false });
  });

  it("advances launch stages and ignores the previous stage's delayed cleanup", () => {
    const first: McLaunchStageEvent = { instance_id: "demo", stage: "auth", progress: 10, label_zh: "验证账号" };
    const last: McLaunchStageEvent = { ...first, run_id: "run-1", stage: "window_ready", progress: 100, label_zh: "就绪" };
    const starting = appReducer(initialState, { type: "launchStage", event: first });
    expect(starting.launchStages.demo).toEqual(first);
    const ready = appReducer(starting, { type: "launchStage", event: last });
    expect(appReducer(ready, { type: "clearLaunchStage", event: first }).launchStages.demo).toEqual(last);
    expect(appReducer(ready, { type: "clearLaunchStage", event: last }).launchStages.demo).toBeUndefined();
  });

  it("tracks concurrent runs by run ID and only retires the exited run's stage", () => {
    const first: McProcessStateEvent = { instance_id: "demo", run_id: "run-A", state: "STARTING" };
    const second: McProcessStateEvent = { ...first, run_id: "run-B" };
    let state = appReducer(initialState, { type: "process", event: first });
    state = appReducer(state, { type: "process", event: { ...first, state: "RUNNING" } });
    state = appReducer(state, { type: "process", event: second });
    expect(state.runningInstances).toEqual([{ ...first, state: "RUNNING" }, second]);
    const stage: McLaunchStageEvent = { instance_id: "demo", run_id: "run-B", stage: "loading", progress: 80, label_zh: "加载中" };
    state = appReducer(state, { type: "launchStage", event: stage });
    state = appReducer(state, { type: "process", event: { ...first, state: "EXITED", exit_code: 1 } });
    expect(state.runningInstances).toEqual([second]);
    expect(state.launchStages.demo).toEqual(stage);
    state = appReducer(state, { type: "process", event: { ...second, state: "EXITED", exit_code: 0 } });
    expect(state.runningInstances).toEqual([]);
    expect(state.launchStages.demo).toBeUndefined();
  });

  it("shows and dismisses the close guard", () => {
    const request = { active_count: 2, labels: ["下载", "安装"] };
    const blocked = appReducer(initialState, { type: "closeGuard", request });
    expect(blocked.closeGuard).toEqual(request);
    expect(appReducer(blocked, { type: "closeGuard", request: null }).closeGuard).toBeNull();
  });

  it("deduplicates approvals without extending deadlines, then dismisses by ID", () => {
    const keep = pending("keep", 1000);
    const dismiss = pending("dismiss", 2000);
    let state = appReducer(initialState, { type: "approvals", l3: [keep, dismiss], feedback: [] });
    state = appReducer(state, { type: "approvals", l3: [pending("keep", 3000)], feedback: [] });
    expect(state.pendingL3).toEqual([keep, dismiss]);
    state = appReducer(state, { type: "syncPendingApprovals", l3: [pending("keep", 4000), dismiss], feedback: [] });
    expect(state.pendingL3).toEqual([keep, dismiss]);
    state = appReducer(state, { type: "dismissL3", id: "dismiss" });
    expect(state.pendingL3).toEqual([keep]);
  });

  it("recovers from log gaps without duplicating replays or exceeding the 5,000-line window", () => {
    const lines = Array.from({ length: MAX_LOG_LINES }, (_, i) => String(i));
    const first = { run_id: "run-log", seq: 1, dropped_frames: 0, lines };
    let state = appReducer(initialState, { type: "logs", batch: first });
    state = appReducer(state, { type: "logs", batch: { ...first, seq: 4, dropped_frames: 1, lines: ["latest"] } });
    state = appReducer(state, { type: "logs", batch: first });
    const log = state.logsByRun.get(first.run_id);
    expect(log).toMatchObject({ seq: 4, droppedFrames: 2 });
    expect(selectLogView(log!.lines, "ALL").rows(0, MAX_LOG_LINES).map((row) => row.text)).toEqual([...lines.slice(1), "latest"]);
  });
});

it("recovers a missed approval and retires a run whose exit was dropped on the capabilities overflow signal", async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  const subscribe = vi.spyOn(api, "subscribeDmcEvents").mockResolvedValue(() => {});
  const approvals = vi.spyOn(api, "fetchPendingApprovals").mockResolvedValue({ l3: [], ai_feedback: [] });
  const call = vi.spyOn(api, "dmcCall").mockImplementation(async (command) => {
    switch (command) {
      case "app.status": return { features: {}, ui_slots: [] };
      case "config.get": return {};
      case "auth.list": return { accounts: [], default_account_id: null };
      case "instance.list":
      case "java.list": return [];
      case "mc.list_active_runs": return [];
      case "tasks.list_active": return { tasks: [], installing_instances: [] };
      default: throw new Error(command);
    }
  });
  const container = document.createElement("div");
  const root = createRoot(container);
  function Observer() {
    const { state } = useAppStore();
    return JSON.stringify({
      runs: state.runningInstances.map((r) => r.run_id),
      approvals: state.pendingL3.map((item) => item.request_id),
      crash: state.crashAlert?.exitCode,
    });
  }
  try {
    await act(() => root.render(createElement(AppProvider, { children: createElement(Observer) })));
    const emit = subscribe.mock.calls[0][0];
    const instance_id = "overflow-demo", run_id = "missed-exit";
    await act(() => {
      emit({ topic: "mc.process_state", payload: { instance_id, run_id, state: "STARTING" } });
      emit({ topic: "desktop.l3_approval_requested", payload: pending("expired", 0) });
    });
    expect(JSON.parse(container.textContent!)).toEqual({ runs: [run_id], approvals: ["expired"] });
    approvals.mockResolvedValue({ l3: [pending("missed", 0)], ai_feedback: [] });
    const recovery = { features: {}, ui_slots: [], dropped_frames: 2 };
    await act(() => emit({ topic: "app.capabilities", payload: recovery }));
    expect(call.mock.calls.filter(([command]) => command === "mc.list_active_runs")).toHaveLength(2);
    expect(call).not.toHaveBeenCalledWith("crash.analyze", expect.anything());
    expect(JSON.parse(container.textContent!)).toEqual({ runs: [], approvals: ["missed"] });
  } finally {
    await act(() => root.unmount());
    localStorage.clear();
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  }
});
