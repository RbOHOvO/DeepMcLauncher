//! Schedule cancellable idle work and defer the data-prefetch implementation until needed.
/** 先延迟 delayMs 再等待主线程空闲执行任务，返回取消句柄防止组件卸载后继续触发。 */
export function scheduleIdle(task: () => void, delayMs: number): () => void {
  if (typeof window === "undefined") return () => {};
  let idleId: number | null = null;
  const win = window as Window & {
    requestIdleCallback?: (cb: () => void, opts?: { timeout: number }) => number;
    cancelIdleCallback?: (id: number) => void;
  };
  const timerId = window.setTimeout(() => {
    if (typeof win.requestIdleCallback === "function") {
      idleId = win.requestIdleCallback(() => {
        idleId = null;
        task();
      }, { timeout: 220 });
    } else {
      task();
    }
  }, delayMs);
  return () => {
    window.clearTimeout(timerId);
    if (idleId !== null && typeof win.cancelIdleCallback === "function") {
      win.cancelIdleCallback(idleId);
    }
  };
}

/** Cancel pending setup as well as any timers it installed after the module arrived. */
export function withPrewarmData(start: (api: typeof import("./prewarm")) => void | (() => void)) {
  let cancelled = false;
  let cleanup: void | (() => void);
  void import("./prewarm").then((api) => {
    if (!cancelled) cleanup = start(api);
  }).catch(() => { /* A later visit can retry speculative work. */ });
  return () => {
    cancelled = true;
    cleanup?.();
  };
}
