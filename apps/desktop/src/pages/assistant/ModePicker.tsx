/** 选择会话的工具执行与审批模式。 */
import { useEffect, useId, useRef, useState, type KeyboardEvent } from "react";
import type { HarnessMode } from "./sessionTypes";

interface ModeSpec {
  id: HarnessMode;
  label: string;
  badge: string;
  tone: "sig" | "ok" | "warn";
  desc: string;
}

const MODE_SPECS: readonly ModeSpec[] = [
  {
    id: "default",
    label: "标准审批",
    badge: "默认",
    tone: "sig",
    desc: "下载与常规新建自动执行，删改数据前确认",
  },
  {
    id: "plan",
    label: "规划只读",
    badge: "只读",
    tone: "ok",
    desc: "仅分析排查，禁止修改文件",
  },
  {
    id: "auto_edit",
    label: "自动写入",
    badge: "自动",
    tone: "warn",
    desc: "沙盒内自动写入，副本应用仍需确认",
  },
];

function ModeGlyph({ mode }: { mode: HarnessMode }) {
  if (mode === "plan") {
    return <svg className="a-mode-icon" viewBox="0 0 16 16" aria-hidden="true">
      <path fill="none" stroke="currentColor" strokeWidth="1.5" d="M1.8 8s2.4-4 6.2-4 6.2 4 6.2 4-2.4 4-6.2 4-6.2-4-6.2-4Z" />
      <rect x="6.8" y="6.8" width="2.4" height="2.4" fill="currentColor" />
    </svg>;
  }
  if (mode === "auto_edit") {
    return <svg className="a-mode-icon" viewBox="0 0 16 16" aria-hidden="true">
      <path fill="none" stroke="currentColor" strokeWidth="1.5" d="M9.2 1.8 3.5 9h4.3l-1 5.2L12.5 7H8.2Z" />
    </svg>;
  }
  return <svg className="a-mode-icon" viewBox="0 0 16 16" aria-hidden="true">
    <path fill="none" stroke="currentColor" strokeWidth="1.5" d="M8 1.8 13.2 4v3.9c0 3.1-2.2 5.3-5.2 6.3-3-1-5.2-3.2-5.2-6.3V4Z" />
    <path fill="none" stroke="currentColor" strokeWidth="1.5" d="M5.7 8.1 7.3 9.7l3.2-3.3" />
  </svg>;
}

export function ModePicker({
  value, disabled, onChange,
}: {
  value: HarnessMode;
  disabled?: boolean;
  onChange: (mode: HarnessMode) => void;
}) {
  const [open, setOpen] = useState(false);
  const [focusIdx, setFocusIdx] = useState(0);
  const rootRef = useRef<HTMLDivElement>(null);
  const triggerRef = useRef<HTMLButtonElement>(null);
  const menuRef = useRef<HTMLDivElement>(null);
  const menuId = useId();

  const currentIdx = Math.max(0, MODE_SPECS.findIndex((m) => m.id === value));
  const current = MODE_SPECS[currentIdx] ?? MODE_SPECS[0];

  useEffect(() => {
    if (!open) return;
    const onDown = (e: PointerEvent) => {
      if (e.target instanceof Node && !rootRef.current?.contains(e.target)) setOpen(false);
    };
    document.addEventListener("pointerdown", onDown);
    return () => document.removeEventListener("pointerdown", onDown);
  }, [open]);

  useEffect(() => {
    if (!open) return;
    const items = menuRef.current?.querySelectorAll<HTMLButtonElement>(".a-model-opt");
    items?.[Math.min(focusIdx, MODE_SPECS.length - 1)]?.focus();
  }, [open, focusIdx]);

  function toggle() {
    if (disabled) return;
    if (open) {
      setOpen(false);
      triggerRef.current?.focus();
    } else {
      setFocusIdx(currentIdx);
      setOpen(true);
    }
  }

  function handleKeyDown(e: KeyboardEvent) {
    if (!open) {
      if (e.key === "ArrowUp" || e.key === "ArrowDown") {
        e.preventDefault();
        setFocusIdx(currentIdx);
        setOpen(true);
      }
      return;
    }
    if (e.key === "Escape") {
      e.preventDefault();
      e.stopPropagation();
      setOpen(false);
      triggerRef.current?.focus();
    } else if (e.key === "ArrowDown") {
      e.preventDefault();
      setFocusIdx((i) => (i + 1) % MODE_SPECS.length);
    } else if (e.key === "ArrowUp") {
      e.preventDefault();
      setFocusIdx((i) => (i - 1 + MODE_SPECS.length) % MODE_SPECS.length);
    }
  }

  return <div ref={rootRef} className={`a-mode-picker${open ? " open" : ""}`} onKeyDown={handleKeyDown}>
    <button ref={triggerRef} type="button" className={`a-mode-trigger tone-${current.tone}`} disabled={disabled}
      aria-label={`执行权限模式，当前 ${current.label}`} aria-haspopup="listbox"
      aria-expanded={open} aria-controls={open ? menuId : undefined}
      title={`${current.label}：${current.desc}`} onClick={toggle}>
      <ModeGlyph mode={current.id} />
      <span className="a-mode-label">{current.label}</span>
      <svg className="a-model-chev" viewBox="0 0 10 6" aria-hidden="true">
        <path fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinecap="square" d="M1.5 4.8 5 1.4l3.5 3.4" />
      </svg>
    </button>

    {open && <div ref={menuRef} id={menuId} className="a-model-menu a-mode-menu" role="listbox" aria-label="权限模式">
      <div className="a-model-head">
        <span>权限模式</span>
      </div>
      <div className="a-model-list">
        {MODE_SPECS.map((item) => {
          const sel = item.id === current.id;
          return <button key={item.id} type="button" role="option" aria-selected={sel} tabIndex={-1}
            className={`a-model-opt${sel ? " sel" : ""}`}
            onClick={() => { onChange(item.id); setOpen(false); triggerRef.current?.focus(); }}>
            <div className="a-model-opt-top">
              <span className={`a-model-dot ${item.tone}`} aria-hidden="true" />
              <strong>{item.label}</strong>
              {sel && <span className="a-model-check" aria-hidden="true">✓</span>}
              <span className="a-model-badges">
                <span className={`a-model-badge ${item.tone}`}>{item.badge}</span>
              </span>
            </div>
            <div className="a-mode-opt-desc">{item.desc}</div>
          </button>;
        })}
      </div>
    </div>}
  </div>;
}
