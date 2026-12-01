/** 图纸式自定义下拉控件，支持键盘导航、焦点回归与点击外部收起。 */
import { useEffect, useId, useLayoutEffect, useRef, useState, type KeyboardEvent, type ReactNode } from "react";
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
  const [openUp, setOpenUp] = useState(false);
  const [truncated, setTruncated] = useState(false);
  const root = useRef<HTMLDivElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  const labelSpan = useRef<HTMLSpanElement>(null);
  const listbox = useRef<HTMLDivElement>(null);
  const id = useId();
  const selected = options.findIndex((item) => item.value === value);
  const current = options[selected] ?? options[0];
  const open = focusIndex !== null && !disabled && options.length > 0;
  const shownLabel = current?.label ?? placeholder ?? "—";

  useLayoutEffect(() => {
    const el = labelSpan.current;
    if (!el) return;
    const measure = () => setTruncated(el.scrollWidth > el.clientWidth + 1);
    measure();
    if (typeof ResizeObserver === "undefined") return;
    const ro = new ResizeObserver(measure);
    ro.observe(el);
    return () => ro.disconnect();
  }, [shownLabel]);

  useLayoutEffect(() => {
    if (!open) return;
    const btnRect = trigger.current?.getBoundingClientRect();
    const host = trigger.current?.closest("#sheet") ?? document.documentElement;
    const hostRect = host.getBoundingClientRect();
    if (!btnRect) return;
    const spaceBelow = hostRect.bottom - btnRect.bottom;
    const spaceAbove = btnRect.top - hostRect.top;
    const scaleY = hostRect.height ? hostRect.height / 941 : 1;
    const estimated = Math.min(268, options.length * 34 + 12) * scaleY;
    setOpenUp(spaceBelow < estimated && spaceAbove > spaceBelow);
  }, [open, options.length]);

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
      const target = items?.[Math.min(focusIndex, options.length - 1)];
      target?.focus();
      target?.scrollIntoView({ block: "nearest" });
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
      return;
    }
    if (open && (event.key === "Home" || event.key === "End")) {
      event.preventDefault();
      setFocusIndex(event.key === "Home" ? 0 : options.length - 1);
      return;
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
        title={truncated && !open ? shownLabel : undefined}
        aria-haspopup="listbox" aria-expanded={open} aria-controls={open ? id : undefined}
        onClick={() => open ? close(true) : setFocusIndex(Math.max(0, selected))}>
        <span ref={labelSpan} className="sw-label">{current?.icon}{shownLabel}</span>
        <svg className="sw-chev" viewBox="0 0 10 6" aria-hidden="true"><path fill="currentColor" d="M0 0h10L5 6z" /></svg>
      </button>
      {truncated && !open && <span className="sw-overflow-tip" role="tooltip">{shownLabel}</span>}
      {open && (
        <div ref={listbox} id={id} className={`sw-menu${alignRight ? " align-right" : ""}${openUp ? " open-up" : ""}`} role="listbox" aria-label={label}>
          {options.map((option) => {
            const chosen = option.value === value;
            return (
              <button type="button" key={option.value} className={`sw-opt${chosen ? " sel" : ""}`}
                role="option" aria-selected={chosen} tabIndex={-1} title={option.label}
                onClick={(event) => pick(option, event.detail === 0)}>
                <span className="sw-label">{option.icon}{option.label}</span>
                {chosen && <span className="sw-check" dangerouslySetInnerHTML={{ __html: ICONS.check }} />}
              </button>
            );
          })}
        </div>
      )}
    </div>
  );
}
