//! 渲染无边框桌面窗口顶部拖拽区、全局下载任务中心入口与最小化/全屏/关闭按钮。
import { CloseGuardModal } from "./shellOverlays";
import { preloadOnIntent } from "@/components/preloadable";
import { memo, useCallback, useEffect, useRef, useState, type MouseEvent } from "react";
import { isTauriRuntime } from "@/api/dmc";
import { TaskCenter } from "./TaskCenter";

let cachedFullscreen = false;

async function withWindow(action: "startDragging" | "minimize" | "close") {
  if (!isTauriRuntime()) return;
  try {
    const { getCurrentWindow } = await import("@tauri-apps/api/window");
    await getCurrentWindow()[action]();
  } catch {
    /* 预览或窗口已关闭时忽略。 */
  }
}

async function readFullscreenState(): Promise<boolean> {
  if (isTauriRuntime()) {
    try {
      const { getCurrentWindow } = await import("@tauri-apps/api/window");
      return await getCurrentWindow().isFullscreen();
    } catch {
      return false;
    }
  }
  return Boolean(document.fullscreenElement);
}

export function startWindowDrag(event: MouseEvent<HTMLElement>) {
  if (cachedFullscreen || event.button !== 0 || event.detail !== 1) return;
  void withWindow("startDragging");
}

export const WindowChrome = memo(function WindowChrome() {
  const [tasksOpen, setTasksOpen] = useState(false);
  const [fullscreen, setFullscreen] = useState(false);
  const togglingRef = useRef(false);
  const toggleTasks = useCallback(() => setTasksOpen((v) => !v), []);
  const closeTasks = useCallback(() => setTasksOpen(false), []);

  const syncFullscreen = useCallback(async () => {
    const active = await readFullscreenState();
    cachedFullscreen = active;
    setFullscreen(active);
  }, []);

  const toggleFullscreen = useCallback(async () => {
    if (togglingRef.current) return;
    togglingRef.current = true;
    try {
      if (isTauriRuntime()) {
        const { getCurrentWindow } = await import("@tauri-apps/api/window");
        const win = getCurrentWindow();
        const next = !(await win.isFullscreen());
        await win.setFullscreen(next);
        cachedFullscreen = next;
        setFullscreen(next);
      } else if (document.fullscreenElement) {
        await document.exitFullscreen();
      } else if (document.documentElement.requestFullscreen) {
        await document.documentElement.requestFullscreen();
      }
    } catch {
      await syncFullscreen();
    } finally {
      togglingRef.current = false;
    }
  }, [syncFullscreen]);

  useEffect(() => {
    let alive = true;
    let unlistenResize: (() => void) | undefined;
    const sync = () => {
      void readFullscreenState().then((active) => {
        if (!alive) return;
        cachedFullscreen = active;
        setFullscreen(active);
      });
    };
    sync();
    window.addEventListener("resize", sync);
    document.addEventListener("fullscreenchange", sync);
    if (isTauriRuntime()) {
      void import("@tauri-apps/api/window")
        .then(({ getCurrentWindow }) => getCurrentWindow().onResized(sync))
        .then((unlisten) => {
          if (alive) unlistenResize = unlisten;
          else unlisten();
        })
        .catch(() => { /* 无窗口监听权限时回退 window resize。 */ });
    }
    return () => {
      alive = false;
      window.removeEventListener("resize", sync);
      document.removeEventListener("fullscreenchange", sync);
      unlistenResize?.();
    };
  }, []);

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.defaultPrevented || event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return;
      if (event.key !== "F11") return;
      event.preventDefault();
      void toggleFullscreen();
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [toggleFullscreen]);

  return (
    <>
      <div
        className={`win-drag${fullscreen ? " is-fullscreen" : ""}`}
        data-tauri-drag-region={fullscreen ? undefined : true}
        aria-hidden="true"
        onMouseDown={startWindowDrag}
      />
      <div className="win-controls" role="group" aria-label="窗口与任务控制">
        <TaskCenter open={tasksOpen} onToggle={toggleTasks} onClose={closeTasks} />
        <span className="win-sep" aria-hidden="true" />
        <button type="button" className="win-btn win-min" aria-label="最小化窗口" title="最小化"
          onClick={() => void withWindow("minimize")}>
          <svg viewBox="0 0 29 29" fill="none" stroke="currentColor" strokeWidth="1.4" strokeLinecap="butt" aria-hidden="true">
            <path d="M3 14.5H26" />
          </svg>
        </button>
        <button
          type="button"
          className="win-btn win-full"
          aria-label={fullscreen ? "退出全屏" : "全屏窗口"}
          aria-pressed={fullscreen}
          title={fullscreen ? "退出全屏 (F11)" : "全屏 (F11)"}
          onClick={() => void toggleFullscreen()}
        >
          <svg viewBox="0 0 29 29" fill="none" stroke="currentColor" strokeWidth="1.4" strokeLinecap="butt" strokeLinejoin="miter" aria-hidden="true">
            {fullscreen ? (
              <path d="M5.5 11.5H11.5V5.5 M23.5 11.5H17.5V5.5 M23.5 17.5H17.5V23.5 M5.5 17.5H11.5V23.5" />
            ) : (
              <path d="M5.5 11.5V5.5H11.5 M17.5 5.5H23.5V11.5 M23.5 17.5V23.5H17.5 M11.5 23.5H5.5V17.5" />
            )}
          </svg>
        </button>
        <button type="button" className="win-btn win-close" aria-label="关闭窗口" title="关闭"
          {...preloadOnIntent(CloseGuardModal.preload)} onClick={() => void withWindow("close")}>
          <svg viewBox="0 0 29 29" fill="none" stroke="currentColor" strokeWidth="1.4" strokeLinecap="butt" aria-hidden="true">
            <path d="M5.5 5.5L23.5 23.5M23.5 5.5L5.5 23.5" />
          </svg>
        </button>
      </div>
    </>
  );
});
