/** 同步游戏进程状态，区分手动停止与崩溃，并在事件丢帧后核对仍在运行的游戏。 */
import { useCallback, useEffect, useRef, type RefObject } from "react";
import { dmcCall, toDmcError } from "@/api/dmc";
import type { ActiveRunRecord, McProcessStateEvent } from "@/api/types";
import {
  analyzeRunCrash, finishLaunchWindow, recordRunExit, recordRunStart,
  restoreLauncherWindow, subscribeLaunchFailures,
} from "@/pages/versions/runHistory";
import type { createAppStateStore } from "./appSelector";
import { invalidatePrefix, logReadKey, preflightKey } from "./dataCache";
import type { RunningInstance } from "./types";
import type { LiveStreamsHub } from "./liveStreams";

export function useRunLifecycle(
  { dispatch, getState }: ReturnType<typeof createAppStateStore>,
  liveHub: LiveStreamsHub,
  active: RefObject<boolean>,
) {
  const stopping = useRef(new Set<string>());
  const runEvents = useRef<Map<string, McProcessStateEvent> | null>(null);

  useEffect(() => subscribeLaunchFailures((event) => dispatch({ type: "clearLaunchStage", event })), [dispatch]);

  const handleProcess = useCallback((process: McProcessStateEvent) => {
    if (process.clone_id !== undefined) return;
    runEvents.current?.set(process.run_id, process);
    dispatch({ type: "process", event: process });
    const { instance_id, run_id, exit_code, message, stop_reason } = process;
    if (process.state !== "EXITED") {
      recordRunStart(instance_id, run_id);
      return;
    }
    const locallyStopped = stopping.current.delete(run_id);
    const stopped = stop_reason === "user_stop" || stop_reason === "cancelled_before_spawn"
      || (!stop_reason && locallyStopped);
    liveHub.pruneExitedLogs(getState().runningInstances);
    invalidatePrefix(logReadKey(instance_id, run_id));
    invalidatePrefix(preflightKey(instance_id));
    const restored = finishLaunchWindow(run_id);
    const exitCode = stop_reason === "normal_exit" ? 0 : exit_code ?? null;
    const firstExit = recordRunExit(instance_id, run_id, stopped ? undefined : exitCode);
    if (!firstExit || stopped || stop_reason === "spawn_failed" || stop_reason === "normal_exit" || exit_code === 0) return;
    if (!restored) restoreLauncherWindow();
    dispatch({ type: "crashAlert", alert: {
      instanceId: instance_id,
      instanceName: getState().instances.find(({ id }) => id === instance_id)?.name ?? instance_id,
      runId: run_id, exitCode: exit_code, message: message?.replaceAll("实例", "版本"), loading: true,
    } });
    void analyzeRunCrash(instance_id, run_id, exit_code).then(
      (report) => dispatch({ type: "crashAnalysis", runId: run_id, result: { report } }),
      (failure: unknown) => dispatch({ type: "crashAnalysis", runId: run_id, result: {
        analyzeError: toDmcError(failure).message.replaceAll("实例", "版本"),
      } }),
    );
  }, [dispatch, getState, liveHub]);

  const reconcileRunningInstances = useCallback(async () => {
    const events = new Map<string, McProcessStateEvent>();
    runEvents.current = events;
    try {
      const snapshot = await dmcCall<ActiveRunRecord[]>("mc.list_active_runs");
      if (!active.current || runEvents.current !== events || !Array.isArray(snapshot)) return;
      const runs = new Map<string, RunningInstance>();
      for (const run of snapshot) {
        if (run.is_clone || run.clone_id !== undefined || run.state === "EXITED") continue;
        runs.set(run.run_id, { ...run, state: run.state });
      }
      for (const event of events.values()) {
        if (event.state === "EXITED") runs.delete(event.run_id);
        else {
          const run = runs.get(event.run_id);
          if (run?.state !== "RUNNING" || event.state === "RUNNING") {
            runs.set(event.run_id, { ...run, ...event, state: event.state });
          }
        }
      }
      for (const run of snapshot) {
        if (runs.has(run.run_id)) recordRunStart(run.instance_id, run.run_id, run.started_at * 1000);
      }
      for (const run of getState().runningInstances) {
        if (runs.has(run.run_id)) continue;
        stopping.current.delete(run.run_id);
        finishLaunchWindow(run.run_id);
        invalidatePrefix(logReadKey(run.instance_id, run.run_id));
        invalidatePrefix(preflightKey(run.instance_id));
      }
      dispatch({ type: "syncActiveRuns", runs: [...runs.values()] });
      liveHub.pruneExitedLogs(getState().runningInstances);
    } finally {
      if (runEvents.current === events) runEvents.current = null;
    }
  }, [active, dispatch, getState, liveHub]);

  const stopRun = useCallback(async (id: string) => {
    stopping.current.add(id);
    try { await dmcCall("mc.stop", { run_id: id }); }
    catch (failure) { stopping.current.delete(id); throw failure; }
  }, []);

  return { handleProcess, reconcileRunningInstances, stopRun };
}
