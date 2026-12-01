/** 统一处理跨平台中文输入法（IME）组合态与 macOS WebKit `compositionend` 后的幽灵回车防误发。 */
import type { KeyboardEvent as ReactKeyboardEvent } from "react";

const GHOST_ENTER_MS = 100;
const MODIFIER_KEYS = new Set(["Shift", "Control", "Alt", "Meta", "CapsLock"]);

const composingTargets = new WeakSet<EventTarget>();
const sawComposingEnter = new WeakSet<EventTarget>();
const lastCompositionEnd = new WeakMap<EventTarget, number>();
const ghostEnterEvents = new WeakSet<Event>();

let installed = false;

function isEditableField(target: EventTarget | null): target is HTMLInputElement | HTMLTextAreaElement {
  return target instanceof HTMLInputElement || target instanceof HTMLTextAreaElement;
}

function isActivelyComposing(event: KeyboardEvent): boolean {
  return Boolean(
    event.isComposing
    || event.keyCode === 229
    || event.key === "Process"
    || (event.target && composingTargets.has(event.target)),
  );
}

/** 安装文档捕获阶段 IME 监听器，拦截全站 `<input>` / `<textarea>` 上屏瞬间紧随的幽灵回车（保留 Shift+Enter 换行）。 */
export function installGlobalImeGuard(): void {
  if (installed || typeof document === "undefined") return;
  installed = true;

  document.addEventListener("compositionstart", (event) => {
    if (!event.target) return;
    composingTargets.add(event.target);
    sawComposingEnter.delete(event.target);
    lastCompositionEnd.delete(event.target);
  }, true);

  document.addEventListener("compositionend", (event) => {
    if (!event.target) return;
    composingTargets.delete(event.target);
    // 仅当组合期间未先行触发过组合态 Enter keydown 时（macOS WebKit 上屏幽灵回车特征）才开启短窗口拦截。
    if (!sawComposingEnter.has(event.target)) {
      lastCompositionEnd.set(event.target, performance.now());
    }
    sawComposingEnter.delete(event.target);
  }, true);

  document.addEventListener("blur", (event) => {
    if (!event.target) return;
    composingTargets.delete(event.target);
    sawComposingEnter.delete(event.target);
    lastCompositionEnd.delete(event.target);
  }, true);

  document.addEventListener("keydown", (event) => {
    const target = event.target;
    if (!target) return;
    if (isActivelyComposing(event)) {
      if (event.key === "Enter" || event.code === "Enter" || event.code === "NumpadEnter") {
        sawComposingEnter.add(target);
      }
      return;
    }
    if (event.key === "Enter" && !event.shiftKey && !event.metaKey && !event.ctrlKey && !event.altKey) {
      const endedAt = lastCompositionEnd.get(target);
      if (endedAt !== undefined) {
        lastCompositionEnd.delete(target);
        if (performance.now() - endedAt <= GHOST_ENTER_MS) {
          ghostEnterEvents.add(event);
          if (isEditableField(target)) event.preventDefault();
        }
      }
      return;
    }
    if (!MODIFIER_KEYS.has(event.key)) {
      lastCompositionEnd.delete(target);
    }
  }, true);
}

/** 判断按键事件是否属于输入法组合中或 macOS WebKit 上屏瞬间附带的幽灵回车。 */
export function isImeEvent(event: ReactKeyboardEvent | KeyboardEvent): boolean {
  const native = "nativeEvent" in event ? event.nativeEvent : event;
  return isActivelyComposing(native) || ghostEnterEvents.has(native);
}
