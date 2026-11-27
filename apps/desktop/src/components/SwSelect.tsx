/** 图纸式自定义下拉控件，支持键盘导航、焦点回归与点击外部收起。 */
import { useEffect, useId, useRef, useState, type KeyboardEvent, type ReactNode } from "react";
import { ICONS } from "@/assets/icons";

export interface SwOption<T extends string> {
  value: T;
  label: string;
  icon?: ReactNode;
}

interface SwSelectProps<T extends string> {
  options: readonly SwOption<T>[];
  value: T;
  onChange: (value: T) => void;
  label: string;
  placeholder?: string;
  variant?: "inline" | "target-sel";
  alignRight?: boolean;
  active?: boolean;
  disabled?: boolean;
}

export function SwSelect<T extends string>({
  options, value, onChange, label, placeholder, variant, alignRight, active, disabled,
}: SwSelectProps<T>) {
  const [focusIndex, setFocusIndex] = useState<number | null>(null);
  const root = useRef<HTMLDivElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  const listbox = useRef<HTMLDivElement>(null);
  const id = useId();
  const selected = options.findIndex((item) => item.value === value);
  const current = options[selected] ?? options[0];
  const open = focusIndex !== null && !disabled && options.length > 0;

  useEffect(() => {
    if (!open) return;
    const dismiss = (event: PointerEvent) => {
      if (event.target instanceof Node && !root.current?.contains(event.target)) setFocusIndex(null);
    };
    document.addEventListener("pointerdown", dismiss);
    return () => document.removeEventListener("pointerdown", dismiss);
  }, [open]);

  useEffect(() => {
    if (open && focusIndex !== null) {
      const items = listbox.current?.querySelectorAll<HTMLButtonElement>(".sw-opt");
      items?.[Math.min(focusIndex, options.length - 1)]?.focus();
    }
  }, [focusIndex, open, options.length]);

  function close(restoreFocus: boolean) {
    setFocusIndex(null);
    if (restoreFocus) trigger.current?.focus();
  }

  function pick(option: SwOption<T>, restoreFocus: boolean) {
    close(restoreFocus);
    onChange(option.value);
  }

  function handleKeys(event: KeyboardEvent) {
    if (event.key === "Escape" && open) {
      event.preventDefault();
      event.stopPropagation();
      close(true);
    }
    if (event.key !== "ArrowUp" && event.key !== "ArrowDown") return;
    if (disabled || options.length === 0) return;
    event.preventDefault();
    const direction = event.key === "ArrowDown" ? 1 : -1;
    setFocusIndex((index) => index === null
      ? selected === -1 && direction === -1 ? options.length - 1 : Math.max(0, selected)
      : (index + direction + options.length) % options.length);
  }

  return (
    <div ref={root} className={`sw-select${variant ? ` ${variant}` : ""}${open ? " open" : ""}`}
      onKeyDown={handleKeys}
      onBlur={(event) => {
        if (event.relatedTarget instanceof Node && !event.currentTarget.contains(event.relatedTarget)) close(false);
      }}>
      <button type="button" ref={trigger} className={`sw-trigger${active ? " active" : ""}`}
        disabled={disabled || !options.length} aria-label={current ? `${label}，${current.label}` : label}
        aria-haspopup="listbox" aria-expanded={open} aria-controls={open ? id : undefined}
        onClick={() => open ? close(true) : setFocusIndex(Math.max(0, selected))}>
        <span className="sw-label">{current?.icon}{current?.label ?? placeholder ?? "—"}</span>
        <svg className="sw-chev" viewBox="0 0 10 6" aria-hidden="true"><path fill="currentColor" d="M0 0h10L5 6z" /></svg>
      </button>
      {open && (
        <div ref={listbox} id={id} className={`sw-menu${alignRight ? " align-right" : ""}`} role="listbox" aria-label={label}>
          {options.map((option) => {
            const chosen = option.value === value;
            return (
              <button type="button" key={option.value} className={`sw-opt${chosen ? " sel" : ""}`}
                role="option" aria-selected={chosen} tabIndex={-1}
                onClick={(event) => pick(option, event.detail === 0)}>
                <span className="sw-label">{option.icon}{option.label}</span>
                {chosen && <span dangerouslySetInnerHTML={{ __html: ICONS.check }} />}
              </button>
            );
          })}
        </div>
      )}
    </div>
  );
}
