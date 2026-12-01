/** 组装桌面状态与稳定动作，并将实时事件分发给对应的订阅者。 */
import {
  createContext, useCallback, useContext, useLayoutEffect, useMemo, useState, useRef,
  type ReactNode,
} from "react";
import { dmcCall, fetchPendingApprovals, resolveAiFeedback, toDmcError } from "@/api/dmc";
import type {
  ActiveTasksSnapshot, AppConfig, DesktopL3ApprovalEvent, DmcEventEnvelope,
  FeedbackDecision, UiSettings,
} from "@/api/types";
import { handleDroppedModpack, isSupportedPackFile } from "@/pages/downloads/importTracker";
import { invalidateDownloadMirrorCaches } from "@/pages/downloads/query";
import { openImportPack } from "@/pages/downloads/navigation";
import { themeFamily } from "@/assets/wallpapers";
import { syncThemeAppIcon } from "@/utils/themeIcon";
import { hasLocalLaunch, observeLaunchStage } from "@/pages/versions/runHistory";
import { useDesktopConnection } from "./useDesktopConnection";
import { useLauncherRefresh } from "./useLauncherRefresh";
import { useRunLifecycle } from "./useRunLifecycle";
import { createLiveStreamsHub, LiveStreamsContext } from "./liveStreams";
import { AppStateContext, createAppStateStore, useAppSelector } from "./appSelector";
import {
  isOled,
  type AiStreamListener,
  type AppActions,
  type AppStore,
  type PendingL3,
  type ToastInput,
} from "./types";

export { useAppSelector, shallowEqual } from "./appSelector";
export {
  useActiveTaskCount, useInstallingTaskInstanceIds, useLiveTasks, useRunLogBuffer,
} from "./liveStreams";

const AppActionsContext = createContext<AppActions | null>(null);

function remainingApproval(event: DesktopL3ApprovalEvent): PendingL3 {
  const seconds = Math.min(60, Math.max(0, event.fixed_timeout_secs));
  return { ...event, deadline: performance.now() + seconds * 1000 };
}

function DocumentTheme() {
  const ui = useAppSelector((state) => state.config?.ui);
  useLayoutEffect(() => {
    const family = themeFamily(ui?.accent);
    const oled = isOled(ui?.theme);
    Object.assign(document.documentElement.dataset, {
      family, mode: oled ? "oled" : "light", theme: oled ? `oled-${family}` : `${family}-paper`,
      grain: ui?.paper_grain === false ? "off" : "on", reduce: ui?.reduce_motion ? "on" : "off",
    });
    syncThemeAppIcon(family, oled);
  }, [ui]);
  return null;
}

export function AppProvider({ children }: { children: ReactNode }) {
  const [store] = useState(createAppStateStore);
  const { dispatch, getState } = store;
  const [liveHub] = useState(createLiveStreamsHub);
  const writes = useRef<Promise<void>>(Promise.resolve());
  const active = useRef(false);
  const aiListeners = useRef(new Set<AiStreamListener>());
  const resolved = useRef(new Set<string>());
  const approvalEventSeq = useRef(0);
  const approvalSnapshotSeq = useRef(0);
  const toastId = useRef(0);
  const intentNonce = useRef(0);

  const pushToast = useCallback((toast: ToastInput) => {
    dispatch({ type: "toast", toast: { ...toast, id: ++toastId.current } });
  }, [dispatch]);
  const report = useCallback((message: string, failure: unknown) => {
    pushToast({ message, tone: "error", error: toDmcError(failure) });
  }, [pushToast]);

  const reconcilePendingApprovals = useCallback(async (attempt = 0): Promise<void> => {
    const requestSequence = ++approvalSnapshotSeq.current;
    const eventSequence = approvalEventSeq.current;
    try {
      const snapshot = await fetchPendingApprovals();
      if (!active.current || requestSequence !== approvalSnapshotSeq.current) return;
      if (approvalEventSeq.current !== eventSequence) {
        if (attempt < 3) await reconcilePendingApprovals(attempt + 1);
        return;
      }
      dispatch({
        type: "syncPendingApprovals",
        l3: snapshot.l3.filter(({ request_id }) => !resolved.current.has(request_id)).map(remainingApproval),
        feedback: snapshot.ai_feedback.filter(({ request_id }) => !resolved.current.has(request_id)),
      });
    } catch {
      // 保留当前审批，等待下一次快照恢复。
    }
  }, [dispatch]);

  const { refreshAll, refreshInventory, refreshConfig, configRevision, capabilitiesRevision } =
    useLauncherRefresh(dispatch, active, report);
  const { handleProcess, reconcileRunningInstances, stopRun } = useRunLifecycle(store, liveHub, active);

  const reconcile = useCallback(async () => {
    invalidateDownloadMirrorCaches();
    const reconcileTasks = async () => {
      const commit = liveHub.beginTaskSnapshot();
      try {
        const snapshot = await dmcCall<ActiveTasksSnapshot>("tasks.list_active");
        commit(active.current ? snapshot : undefined);
      } catch (failure) {
        commit();
        if (active.current) report("读取后台任务失败", failure);
      }
    };
    await Promise.all([
      refreshAll(),
      reconcilePendingApprovals(),
      reconcileRunningInstances().catch((failure: unknown) => {
        if (active.current) report("读取在运行游戏失败", failure);
      }),
      reconcileTasks(),
    ]);
  }, [active, liveHub, reconcilePendingApprovals, reconcileRunningInstances, refreshAll, report]);

  const handleEvent = useCallback((event: DmcEventEnvelope) => {
    const payload = event.payload;
    const lostState = payload && (("dropped_frames" in payload && Number(payload.dropped_frames) > 0)
      || ("state_loss" in payload && payload.state_loss === true));
    if (lostState && event.topic !== "app.capabilities") void reconcile();
    switch (event.topic) {
      case "task.progress_batch":
        liveHub.applyTasks(event.payload);
        break;
      case "mc.log_batch":
        liveHub.applyLogs(event.payload, getState().runningInstances);
        break;
      case "mc.process_state":
        handleProcess(event.payload);
        if (event.payload.clone_id === undefined && event.payload.stop_reason === "spawn_failed"
          && !hasLocalLaunch(event.payload.instance_id)) {
          pushToast({ tone: "error", message: "游戏启动未完成。" });
        }
        break;
      case "mc.launch_stage": {
        const stage = event.payload;
        if (!observeLaunchStage(stage)) break;
        dispatch({ type: "launchStage", event: stage });
        if ((stage.failed || stage.stage === "failed") && stage.stage !== "cancelled"
          && !hasLocalLaunch(stage.instance_id)) {
          pushToast({ tone: "error", message: "游戏启动未完成。" });
        }
        if (stage.stage === "window_ready" && !stage.failed) {
          window.setTimeout(() => dispatch({ type: "clearLaunchStage", event: stage }), 1800);
        }
        break;
      }
      case "app.capabilities": {
        capabilitiesRevision.current++;
        const { features, ui_slots } = event.payload;
        dispatch({ type: "capabilities", capabilities: { features, ui_slots } });
        if (lostState) void reconcile();
        else {
          invalidateDownloadMirrorCaches();
          void refreshConfig();
          void refreshInventory();
        }
        break;
      }
      case "instance.inventory_changed":
        void refreshInventory();
        break;
      case "config.changed":
        invalidateDownloadMirrorCaches();
        void refreshConfig();
        break;
      case "ai.stream_delta":
        for (const listener of aiListeners.current) {
          try { listener(event.payload); } catch (failure) { report("助手流订阅出错", failure); }
        }
        break;
      case "desktop.close_requested":
        dispatch({ type: "closeGuard", request: event.payload });
        break;
      case "desktop.open_modpack": {
        const path = event.payload?.path;
        if (typeof path !== "string" || !isSupportedPackFile(path)) break;
        void handleDroppedModpack(path, {
          onToast: (tone, message, error) => pushToast({ tone, message, error }),
          onSuccess: async ({ instance_id }) => {
            await refreshAll();
            dispatch({ type: "selectInstance", id: instance_id });
          },
        });
        openImportPack();
        dispatch({ type: "navigate", page: "downloads" });
        break;
      }
      case "desktop.l3_approval_requested":
        approvalEventSeq.current++;
        if (!resolved.current.has(event.payload.request_id)) {
          dispatch({ type: "approvals", l3: [remainingApproval(event.payload)], feedback: [] });
        }
        break;
      case "ai.feedback_requested":
        approvalEventSeq.current++;
        if (!resolved.current.has(event.payload.request_id)) {
          dispatch({ type: "approvals", l3: [], feedback: [event.payload] });
        }
        break;
    }
  }, [capabilitiesRevision, dispatch, getState, handleProcess, liveHub, pushToast,
    reconcile, refreshAll, refreshConfig, refreshInventory, report]);

  useDesktopConnection(active, handleEvent, reconcile, report);

  const replyToAiFeedback = useCallback(async (id: string, decision: FeedbackDecision, items?: string[]) => {
    const accepted = await resolveAiFeedback(id, decision, items);
    approvalEventSeq.current++;
    resolved.current.add(id);
    dispatch({ type: "dismissAiFeedback", id });
    if (!accepted) {
      pushToast({ tone: "info", message: "此反馈请求已结束或已过期。" });
    }
    return accepted;
  }, [dispatch, pushToast]);
  const updateUi = useCallback((patch: Partial<UiSettings>) => {
    const nextWrite = writes.current.then(async () => {
      const config = getState().config;
      if (!config) throw toDmcError(undefined);
      const version = ++configRevision.current;
      const updated = await dmcCall<AppConfig>("config.update", { ui: { ...config.ui, ...patch } });
      if (configRevision.current === version) {
        configRevision.current++;
        dispatch({ type: "config", config: updated });
      } else {
        await refreshConfig();
      }
    });
    writes.current = nextWrite.catch(() => {});
    return nextWrite;
  }, [configRevision, dispatch, getState, refreshConfig]);
  const subscribeAiStream = useCallback((listener: AiStreamListener) => {
    aiListeners.current.add(listener);
    return () => { aiListeners.current.delete(listener); };
  }, []);

  const actions = useMemo<AppActions>(() => ({
    refreshAll, pushToast, updateUi, subscribeAiStream, stopRun, replyToAiFeedback, reconcilePendingApprovals,
    navigate: (page) => dispatch({ type: "navigate", page }),
    setSelectedInstanceId: (id) => dispatch({ type: "selectInstance", id }),
    dismissToast: (id) => dispatch({ type: "dismissToast", id }),
    clearTaskHistory: liveHub.clearHistory,
    dismissCloseGuard: () => dispatch({ type: "closeGuard", request: null }),
    dismissCrashAlert: () => dispatch({ type: "crashAlert", alert: null }),
    dismissL3: (id) => {
      approvalEventSeq.current++;
      resolved.current.add(id);
      dispatch({ type: "dismissL3", id });
    },
    openVersionTab: (instanceId, tabIndex, runId) => dispatch({
      type: "openVersionTab", intent: { instanceId, tabIndex, runId, nonce: ++intentNonce.current },
    }),
    openVersionAssistant: (instanceId) => dispatch({
      type: "openVersionAssistant", target: { instanceId, nonce: ++intentNonce.current },
    }),
    consumeAssistantTarget: (nonce) => dispatch({ type: "consumeAssistantTarget", nonce }),
    openCrashRepairInAssistant: (request) => dispatch({
      type: "repairRequest", request: { ...request, nonce: ++intentNonce.current },
    }),
    clearPendingRepairRequest: () => dispatch({ type: "repairRequest", request: null }),
  }), [dispatch, liveHub, refreshAll, pushToast, updateUi, subscribeAiStream, stopRun,
    replyToAiFeedback, reconcilePendingApprovals]);

  return (
    <LiveStreamsContext.Provider value={liveHub}>
      <AppActionsContext.Provider value={actions}>
        <AppStateContext.Provider value={store}>
          <DocumentTheme />
          {children}
        </AppStateContext.Provider>
      </AppActionsContext.Provider>
    </LiveStreamsContext.Provider>
  );
}

export function useAppStore(): AppStore {
  const actions = useAppActions();
  const state = useAppSelector((snapshot) => snapshot);
  return useMemo(() => ({ ...actions, state }), [actions, state]);
}

/** 仅订阅稳定动作句柄，不受状态变更触发重渲染。 */
export function useAppActions(): AppActions {
  const actions = useContext(AppActionsContext);
  if (!actions) throw new Error("AppProvider 尚未挂载。");
  return actions;
}
