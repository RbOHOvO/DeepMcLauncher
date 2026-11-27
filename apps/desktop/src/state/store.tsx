/** React 全局状态、并行水合、桌面事件订阅与独立 AI 流分发。 */
import {
  createContext, useCallback, useContext, useEffect, useLayoutEffect, useMemo, useReducer, useRef,
  type ReactNode,
} from "react";
import { dmcCall, fetchPendingApprovals, resolveAiFeedback, subscribeDmcEvents, toDmcError } from "@/api/dmc";
import type {
  AccountList, AppCapabilitiesEvent, AppConfig, DesktopL3ApprovalEvent, DmcEventEnvelope,
  FeedbackDecision, InstanceRecord, JavaRuntime, UiSettings,
} from "@/api/types";
import { themeFamily } from "@/assets/wallpapers";
import { syncAfterInstanceMutation } from "./dataCache";
import { appReducer, initialState } from "./reducer";
import { isOled, type AiStreamListener, type AppState, type NavPage, type PendingL3, type ToastItem } from "./types";

type ToastInput = Omit<ToastItem, "id">;

interface AppStore {
  state: AppState;
  navigate: (page: NavPage) => void;
  refreshAll: () => Promise<void>;
  updateUi: (patch: Partial<UiSettings>) => Promise<void>;
  pushToast: (toast: ToastInput) => void;
  dismissToast: (id: number) => void;
  setSelectedInstanceId: (id: string | null) => void;
  subscribeAiStream: (listener: AiStreamListener) => () => void;
  dismissL3: (id: string) => void;
  replyToAiFeedback: (id: string, decision: FeedbackDecision, items?: string[]) => Promise<boolean>;
  stopRun: (id: string) => Promise<void>;
}

const AppContext = createContext<AppStore | null>(null);

function remainingApproval(event: DesktopL3ApprovalEvent): PendingL3 {
  const seconds = Math.min(60, Math.max(0, event.fixed_timeout_secs));
  return { ...event, deadline: performance.now() + seconds * 1000 };
}

export function AppProvider({ children }: { children: ReactNode }) {
  const [state, dispatch] = useReducer(appReducer, initialState);
  const config = useRef<AppConfig | null>(null);
  const configRevision = useRef(0);
  const capabilitiesRevision = useRef(0);
  const writes = useRef<Promise<void>>(Promise.resolve());
  const refresh = useRef<Promise<void> | null>(null);
  const active = useRef(false);
  const connection = useRef<ReturnType<typeof subscribeDmcEvents> | null>(null);
  const aiListeners = useRef(new Set<AiStreamListener>());
  const resolved = useRef(new Set<string>());
  const stopping = useRef(new Set<string>());
  const instanceRevs = useRef(new Map<string, number>());
  const toastId = useRef(0);

  const pushToast = useCallback((toast: ToastInput) => {
    dispatch({ type: "toast", toast: { ...toast, id: ++toastId.current } });
  }, []);
  const report = useCallback((message: string, failure: unknown) => {
    pushToast({ message, tone: "error", error: toDmcError(failure) });
  }, [pushToast]);
  const setConfig = useCallback((next: AppConfig) => {
    config.current = next;
    dispatch({ type: "config", config: next });
  }, []);

  const refreshAll = useCallback((): Promise<void> => {
    if (refresh.current) return refresh.current;
    const configVersion = configRevision.current;
    const capabilitiesVersion = capabilitiesRevision.current;
    const load = <T,>(request: Promise<T>, apply: (data: T) => void, label: string) =>
      request.then((data) => { if (active.current) apply(data); }).catch((failure: unknown) => {
        if (active.current) report(label, failure);
      });

    refresh.current = Promise.all([
      load(dmcCall<AppCapabilitiesEvent>("app.status"), (capabilities) => {
        if (capabilitiesRevision.current === capabilitiesVersion) dispatch({ type: "capabilities", capabilities });
      }, "读取功能状态失败"),
      load(dmcCall<AppConfig>("config.get"), (next) => {
        if (configRevision.current === configVersion) setConfig(next);
      }, "读取设置失败"),
      load(dmcCall<AccountList>("auth.list"), (accounts) => dispatch({ type: "accounts", accounts }), "读取账号失败"),
      load(dmcCall<InstanceRecord[]>("instance.list"), (instances) => {
        const prevRevs = instanceRevs.current;
        const nextRevs = new Map<string, number>();
        for (const item of instances) {
          nextRevs.set(item.id, item.mutation_rev);
          const oldRev = prevRevs.get(item.id);
          if (oldRev !== undefined && oldRev !== item.mutation_rev) {
            syncAfterInstanceMutation(item.id, { mods: true, snapshots: true });
          }
        }
        instanceRevs.current = nextRevs;
        dispatch({ type: "instances", instances });
      }, "读取版本失败"),
      load(dmcCall<JavaRuntime[]>("java.list"), (java) => dispatch({ type: "java", java }), "读取 Java 失败"),
      load(fetchPendingApprovals(), (snapshot) => {
        dispatch({
          type: "approvals",
          l3: snapshot.l3.filter(({ request_id }) => !resolved.current.has(request_id)).map(remainingApproval),
          feedback: snapshot.ai_feedback.filter(({ request_id }) => !resolved.current.has(request_id)),
        });
      }, "读取待处理审批失败"),
    ]).then(() => {
      if (active.current) dispatch({ type: "initialized" });
    }).finally(() => { refresh.current = null; });
    return refresh.current;
  }, [report, setConfig]);

  const handleEvent = useCallback((event: DmcEventEnvelope) => {
    switch (event.topic) {
      case "task.progress_batch":
        dispatch({ type: "tasks", batch: event.payload });
        break;
      case "mc.log_batch":
        dispatch({ type: "logs", batch: event.payload });
        break;
      case "mc.process_state": {
        const process = event.payload;
        const unexpected = process.state === "EXITED" && !stopping.current.delete(process.run_id)
          && process.exit_code !== 0;
        const crash: ToastItem | undefined = unexpected ? {
          id: ++toastId.current, tone: "error",
          message: `游戏异常退出${process.exit_code === undefined ? "" : `（${process.exit_code}）`}`,
          error: process.message ? { code: "INTERNAL_ERROR", message: process.message, retryable: false } : undefined,
        } : undefined;
        dispatch({ type: "process", event: process, crash });
        break;
      }
      case "app.capabilities":
        capabilitiesRevision.current++;
        dispatch({ type: "capabilities", capabilities: event.payload });
        break;
      case "ai.stream_delta":
        for (const listener of aiListeners.current) {
          try { listener(event.payload); } catch (failure) { report("助手流订阅出错", failure); }
        }
        break;
      case "desktop.l3_approval_requested":
        if (!resolved.current.has(event.payload.request_id)) {
          dispatch({ type: "approvals", l3: [remainingApproval(event.payload)], feedback: [] });
        }
        break;
      case "ai.feedback_requested":
        if (!resolved.current.has(event.payload.request_id)) {
          dispatch({ type: "approvals", l3: [], feedback: [event.payload] });
        }
        break;
    }
  }, [report]);

  useEffect(() => {
    active.current = true;
    if (!connection.current) {
      const listener = subscribeDmcEvents((event) => { if (active.current) handleEvent(event); });
      connection.current = listener;
      void listener.then(
        () => { if (active.current) void refreshAll(); },
        (failure: unknown) => {
          if (!active.current) return;
          report("连接实时事件失败", failure);
          void refreshAll();
        },
      );
    }
    return () => {
      active.current = false;
      // 恢复 StrictMode 的同步重挂载时复用同一条监听。
      queueMicrotask(() => {
        if (active.current || !connection.current) return;
        void connection.current.then((unlisten) => unlisten()).catch(() => {});
        connection.current = null;
      });
    };
  }, [handleEvent, refreshAll, report]);

  const ui = state.config?.ui;
  useLayoutEffect(() => {
    const family = themeFamily(ui?.accent);
    const oled = isOled(ui?.theme);
    Object.assign(document.documentElement.dataset, {
      family, mode: oled ? "oled" : "light", theme: oled ? `oled-${family}` : `${family}-paper`,
      grain: ui?.paper_grain === false ? "off" : "on", reduce: ui?.reduce_motion ? "on" : "off",
    });
  }, [ui]);

  const actions = useMemo<Omit<AppStore, "state">>(() => ({
    navigate: (page) => dispatch({ type: "navigate", page }),
    setSelectedInstanceId: (id) => dispatch({ type: "selectInstance", id }),
    dismissToast: (id) => dispatch({ type: "dismissToast", id }),
    dismissL3: (id) => {
      resolved.current.add(id);
      dispatch({ type: "dismissL3", id });
    },
    async replyToAiFeedback(id, decision, items) {
      const accepted = await resolveAiFeedback(id, decision, items);
      resolved.current.add(id);
      dispatch({ type: "dismissAiFeedback", id });
      return accepted;
    },
    async stopRun(id) {
      stopping.current.add(id);
      try { await dmcCall("mc.stop", { run_id: id }); }
      catch (failure) { stopping.current.delete(id); throw failure; }
    },
    refreshAll,
    pushToast,
    updateUi(patch) {
      const nextWrite = writes.current.then(async () => {
        if (!config.current) throw toDmcError(undefined);
        configRevision.current++;
        try {
          setConfig(await dmcCall<AppConfig>("config.update", { ui: { ...config.current.ui, ...patch } }));
        } finally {
          configRevision.current++;
        }
      });
      writes.current = nextWrite.catch(() => {});
      return nextWrite;
    },
    subscribeAiStream(listener) {
      aiListeners.current.add(listener);
      return () => { aiListeners.current.delete(listener); };
    },
  }), [pushToast, refreshAll, setConfig]);

  const value = useMemo(() => ({ ...actions, state }), [actions, state]);
  return <AppContext.Provider value={value}>{children}</AppContext.Provider>;
}

export function useAppStore(): AppStore {
  const store = useContext(AppContext);
  if (!store) throw new Error("AppProvider 尚未挂载。");
  return store;
}
