/** 管理版本页的异步读取（接入全应用共享 dataCache）、失效刷新与防重入写操作。 */
import { useCallback, useEffect, useRef, useState, type DependencyList } from "react";
import { toDmcError } from "@/api/dmc";
import type { InstanceRecord } from "@/api/types";
import { useCachedQuery } from "@/state/dataCache";

export function launchStatus(instance: InstanceRecord): string {
  return instance.runtime.java_mode === "custom" || instance.runtime.extra_jvm_args.length
    ? "等待桌面 L3 审批…" : "正在启动游戏…";
}

function describeFailure(failure: unknown): string {
  if (failure instanceof Error) return failure.message;
  const { code, message, hint } = toDmcError(failure);
  if (code === "INSTANCE_BUSY" && /unfinished operation|pending_op|未完成|未恢复/i.test(message)) {
    return "版本有未完成的写入。请在「配置快照」中检查并恢复中断操作。";
  }
  return [code, message.replaceAll("实例", "版本"), hint?.replaceAll("实例", "版本")].filter(Boolean).join(" · ");
}

export function useOperation() {
  const [busy, setBusy] = useState("");
  const [error, setError] = useState("");
  const locked = useRef(false);
  const run = useCallback(async (label: string, action: () => Promise<void>) => {
    if (locked.current) return;
    locked.current = true;
    setError("");
    // 180ms 内完成的本地操作不弹出进度条也不置灰全页按钮，避免列表跳动与按钮闪烁。
    const timer = window.setTimeout(() => { if (locked.current) setBusy(label); }, 180);
    try {
      await action();
    } catch (failure) {
      setError(describeFailure(failure));
    } finally {
      window.clearTimeout(timer);
      locked.current = false;
      setBusy("");
    }
  }, []);
  return { busy, error, run };
}

export function useQuery<T>(load: () => Promise<T>, deps: DependencyList, cacheKey?: string) {
  const fallbackKey = useRef(`local:${Math.random().toString(36).slice(2)}`);
  const effectiveKey = cacheKey ?? `${fallbackKey.current}:${JSON.stringify(deps)}`;
  const query = useCachedQuery<T>(effectiveKey, load, {
    formatError: describeFailure,
  });
  const [slow, setSlow] = useState(false);

  useEffect(() => {
    if (!query.loading) { setSlow(false); return; }
    const timer = window.setTimeout(() => setSlow(true), 180);
    return () => window.clearTimeout(timer);
  }, [query.loading, effectiveKey]);

  return {
    data: query.data,
    loading: query.loading && slow,
    error: query.error ?? "",
    reload: query.retry,
  };
}
