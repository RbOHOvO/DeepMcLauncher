/** 对标 DeepSeek Harness（ui-context-menu）的统一右键菜单层：画布坐标换算、边界防裁切、键盘导航与 Shift 原生回退。 */
import {
  createContext, useCallback, useContext, useEffect, useLayoutEffect, useMemo, useRef, useState,
  type KeyboardEvent as ReactKeyboardEvent, type MouseEvent as ReactMouseEvent, type ReactNode,
} from "react";

export type ContextMenuEntry =
  | { kind: "separator"; id?: string }
  | { kind: "header"; label: string; id?: string }
  | {
    kind?: "item";
    id: string;
    label: string;
    shortcut?: string;
    danger?: boolean;
    disabled?: boolean;
    onSelect: () => void | Promise<void>;
  };

type ActionEntry = Extract<ContextMenuEntry, { id: string; label: string; onSelect: () => void | Promise<void> }>;

interface MenuState {
  x: number;
  y: number;
  entries: ContextMenuEntry[];
  returnFocus: HTMLElement | null;
}

interface ContextMenuApi {
  openMenu: (event: ReactMouseEvent | ReactKeyboardEvent, entries: ContextMenuEntry[]) => void;
  closeMenu: () => void;
}

const ContextMenuCtx = createContext<ContextMenuApi | null>(null);
const SHEET_W = 1672;
const SHEET_H = 941;
const EDGE_PAD = 12;

function toSheetCoords(clientX: number, clientY: number): { x: number; y: number } {
  const sheet = document.getElementById("sheet");
  if (!sheet) return { x: clientX, y: clientY };
  const rect = sheet.getBoundingClientRect();
  const scaleX = rect.width ? rect.width / SHEET_W : 1;
  const scaleY = rect.height ? rect.height / SHEET_H : 1;
  return {
    x: (clientX - rect.left) / scaleX,
    y: (clientY - rect.top) / scaleY,
  };
}

function isAction(entry: ContextMenuEntry): entry is ActionEntry {
  return entry.kind !== "separator" && entry.kind !== "header";
}

function normalizeEntries(entries: ContextMenuEntry[]): ContextMenuEntry[] {
  const out: ContextMenuEntry[] = [];
  for (const entry of entries) {
    if (entry.kind === "separator") {
      if (out.length === 0 || out[out.length - 1].kind === "separator") continue;
    }
    out.push(entry);
  }
  while (out.length > 0 && out[out.length - 1].kind === "separator") out.pop();
  return out;
}

export function ContextMenuProvider({ children }: { children: ReactNode }) {
  const [menu, setMenu] = useState<MenuState | null>(null);

  const closeMenu = useCallback(() => {
    setMenu((prev) => {
      if (prev?.returnFocus && document.contains(prev.returnFocus)) {
        requestAnimationFrame(() => prev.returnFocus?.focus({ preventScroll: true }));
      }
      return null;
    });
  }, []);

  const openMenu = useCallback((event: ReactMouseEvent | ReactKeyboardEvent, rawEntries: ContextMenuEntry[]) => {
    // 对齐 dsh：按住 Shift 右键时回退到系统/浏览器原生菜单。
    if (event.type === "contextmenu" && "shiftKey" in event && event.shiftKey) return;
    const entries = normalizeEntries(rawEntries);
    if (!entries.some(isAction)) return;
    event.preventDefault();
    event.stopPropagation();

    let pt: { x: number; y: number };
    if (event.type === "contextmenu" && "clientX" in event) {
      pt = toSheetCoords(event.clientX, event.clientY);
    } else {
      const box = (event.currentTarget as HTMLElement).getBoundingClientRect();
      pt = toSheetCoords(box.left, box.bottom + 4);
    }
    const returnFocus = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    setMenu({ x: pt.x, y: pt.y, entries, returnFocus });
  }, []);

  const value = useMemo<ContextMenuApi>(() => ({ openMenu, closeMenu }), [openMenu, closeMenu]);

  return <ContextMenuCtx.Provider value={value}>
    {children}
    {menu && <ContextMenuLayer menu={menu} onClose={closeMenu} />}
  </ContextMenuCtx.Provider>;
}

export function useContextMenu(): ContextMenuApi {
  const ctx = useContext(ContextMenuCtx);
  if (!ctx) throw new Error("useContextMenu must be used inside ContextMenuProvider");
  return ctx;
}

/** 供元素挂载的 `Shift+F10` / `ContextMenu` 键盘快捷键辅助。 */
export function isContextMenuKey(event: ReactKeyboardEvent): boolean {
  return event.key === "ContextMenu" || (event.shiftKey && event.key === "F10");
}

function ContextMenuLayer({ menu, onClose }: { menu: MenuState; onClose: () => void }) {
  const ref = useRef<HTMLDivElement>(null);
  const [pos, setPos] = useState({ left: menu.x, top: menu.y, ready: false });
  const [activeId, setActiveId] = useState<string>("");
  const enabledItems = menu.entries.filter((e): e is ActionEntry => isAction(e) && !e.disabled);

  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    const sheet = document.getElementById("sheet");
    const sheetRect = sheet?.getBoundingClientRect();
    const scaleX = sheetRect?.width ? sheetRect.width / SHEET_W : 1;
    const scaleY = sheetRect?.height ? sheetRect.height / SHEET_H : 1;
    const box = el.getBoundingClientRect();
    const w = box.width ? box.width / scaleX : (el.offsetWidth || 220);
    const h = box.height ? box.height / scaleY : (el.offsetHeight || 160);
    const left = menu.x + w > SHEET_W - EDGE_PAD
      ? Math.max(EDGE_PAD, menu.x - w)
      : Math.max(EDGE_PAD, menu.x);
    const top = menu.y + h > SHEET_H - EDGE_PAD
      ? Math.max(EDGE_PAD, menu.y - h)
      : Math.max(EDGE_PAD, menu.y);
    setPos({ left: Math.round(left), top: Math.round(top), ready: true });
    setActiveId(enabledItems[0]?.id ?? "");
    el.focus({ preventScroll: true });
  // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [menu]);

  useEffect(() => {
    const onPointer = (ev: PointerEvent) => {
      if (ev.target instanceof Node && ref.current?.contains(ev.target)) return;
      onClose();
    };
    const onDismiss = () => onClose();
    const onKey = (ev: KeyboardEvent) => {
      if (ev.key === "Escape") { ev.preventDefault(); onClose(); }
    };
    document.addEventListener("pointerdown", onPointer, true);
    window.addEventListener("resize", onDismiss);
    window.addEventListener("blur", onDismiss);
    document.addEventListener("keydown", onKey, true);
    return () => {
      document.removeEventListener("pointerdown", onPointer, true);
      window.removeEventListener("resize", onDismiss);
      window.removeEventListener("blur", onDismiss);
      document.removeEventListener("keydown", onKey, true);
    };
  }, [onClose]);

  function activate(item: ActionEntry) {
    if (item.disabled) return;
    onClose();
    void item.onSelect();
  }

  function onKeyDown(event: ReactKeyboardEvent<HTMLDivElement>) {
    if (!enabledItems.length) return;
    const idx = enabledItems.findIndex((i) => i.id === activeId);
    if (event.key === "ArrowDown") {
      event.preventDefault();
      setActiveId(enabledItems[(idx + 1) % enabledItems.length].id);
    } else if (event.key === "ArrowUp") {
      event.preventDefault();
      setActiveId(enabledItems[(idx - 1 + enabledItems.length) % enabledItems.length].id);
    } else if (event.key === "Home") {
      event.preventDefault();
      setActiveId(enabledItems[0].id);
    } else if (event.key === "End") {
      event.preventDefault();
      setActiveId(enabledItems[enabledItems.length - 1].id);
    } else if (event.key === "Enter" || event.key === " ") {
      event.preventDefault();
      const target = enabledItems[idx >= 0 ? idx : 0];
      if (target) activate(target);
    }
  }

  return <div ref={ref} className="ctx-menu" role="menu" tabIndex={-1}
    style={{ left: pos.left, top: pos.top, visibility: pos.ready ? "visible" : "hidden" }}
    onContextMenu={(e) => e.preventDefault()}
    onKeyDown={onKeyDown}>
    {menu.entries.map((entry, idx) => {
      if (entry.kind === "separator") {
        return <div key={entry.id ?? `sep_${idx}`} className="ctx-sep" role="separator" />;
      }
      if (entry.kind === "header") {
        return <div key={entry.id ?? `hdr_${idx}`} className="ctx-header" role="presentation">{entry.label}</div>;
      }
      const focused = activeId === entry.id && !entry.disabled;
      return <button key={entry.id} type="button" role="menuitem"
        className={`ctx-item${entry.danger ? " danger" : ""}${focused ? " is-active" : ""}`}
        disabled={entry.disabled}
        onMouseEnter={() => { if (!entry.disabled) setActiveId(entry.id); }}
        onClick={() => activate(entry)}>
        <span className="ctx-label">{entry.label}</span>
        {entry.shortcut && <kbd className="ctx-kbd">{entry.shortcut}</kbd>}
      </button>;
    })}
  </div>;
}
