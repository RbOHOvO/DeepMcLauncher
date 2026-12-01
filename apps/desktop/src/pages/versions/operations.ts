//! 管理版本页的异步读取（接入全应用共享 dataCache）、失效刷新与防重入写操作。
import { useCallback, useEffect, useRef, useState } from "react";
import { toDmcError } from "@/api/dmc";
import { useAppActions } from "@/state/store";
import { formatModError } from "./modActions";
import { useDelayedLoading } from "@/utils/useDelayedLoading";
import { useCachedQuery } from "@/state/dataCache";

export function useOperation() {
  const { pushToast } = useAppActions();
  const [busy, setBusy] = useState("");
  const [error, setError] = useState("");
  const alive = useRef(true);
  const locked = useRef(false);
  const timerRef = useRef<number | null>(null);

  useEffect(() => {
    alive.current = true;
    return () => {
      alive.current = false;
      if (timerRef.current !== null) {
        window.clearTimeout(timerRef.current);
        timerRef.current = null;
      }
    };
  }, []);

  const run = useCallback(async (label: string, action: () => Promise<void>) => {
    if (locked.current) return;
    locked.current = true;
    setError("");
    // 180ms 内完成的本地操作不弹出进度条也不置灰全页按钮，避免列表跳动与按钮闪烁。
    timerRef.current = window.setTimeout(() => {
      timerRef.current = null;
      if (alive.current && locked.current) setBusy(label);
    }, 180);
    try {
      await action();
    } catch (failure) {
      const reason = toDmcError(failure);
      if (reason.hint?.includes("retry_action=authlib_injector")) {
        pushToast({ tone: "error", message: "外置登录组件未就绪", error: reason });
      } else if (alive.current) {
        setError(formatModError(failure));
      }
    } finally {
      if (timerRef.current !== null) {
        window.clearTimeout(timerRef.current);
        timerRef.current = null;
      }
      locked.current = false;
      if (alive.current) setBusy("");
    }
  }, [pushToast]);
  return { busy, error, run };
}

export function useQuery<T>(load: () => Promise<T>, key: string | null) {
  const query = useCachedQuery(key, load, { formatError: formatModError });
  const loading = useDelayedLoading(query.loading, key);
  return {
    data: query.data,
    loading,
    fetching: query.fetching,
    error: query.error ?? "",
    reload: query.retry,
  };
}
