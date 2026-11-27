/** 渲染无边框桌面窗口顶部拖拽区，并以十字准星同款极细标线呈现最小化/关闭按钮。 */
import type { MouseEvent } from "react";
import { isTauriRuntime } from "@/api/dmc";

async function withWindow(action: "startDragging" | "minimize" | "close") {
  if (!isTauriRuntime()) return;
  try {
    const { getCurrentWindow } = await import("@tauri-apps/api/window");
    await getCurrentWindow()[action]();
  } catch {
    /* 预览或窗口已关闭时忽略。 */
  }
}

export function startWindowDrag(event: MouseEvent<HTMLElement>) {
  if (event.button !== 0 || event.detail !== 1) return;
  void withWindow("startDragging");
}

export function WindowChrome() {
  return (
    <>
      <div className="win-drag" data-tauri-drag-region aria-hidden="true" onMouseDown={startWindowDrag} />
      <div className="win-controls" role="group" aria-label="窗口控制">
        <button type="button" className="win-btn win-min" aria-label="最小化窗口" title="最小化"
          onClick={() => void withWindow("minimize")}>
          <svg viewBox="0 0 29 29" fill="none" stroke="currentColor" strokeWidth="1.4" strokeLinecap="butt" aria-hidden="true">
            <path d="M3 14.5H26" />
          </svg>
        </button>
        <button type="button" className="win-btn win-close" aria-label="关闭窗口" title="关闭"
          onClick={() => void withWindow("close")}>
          <svg viewBox="0 0 29 29" fill="none" stroke="currentColor" strokeWidth="1.4" strokeLinecap="butt" aria-hidden="true">
            <path d="M5.5 5.5L23.5 23.5M23.5 5.5L5.5 23.5" />
          </svg>
        </button>
      </div>
    </>
  );
}
