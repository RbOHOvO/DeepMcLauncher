/** 选择会话使用的模型档案与思考深度。 */
import { useEffect, useId, useRef, useState, type KeyboardEvent } from "react";
import type { AiProfileSafeView } from "@/api/types";
import { formatContextWindow } from "./humanFormat";
import type { ReasoningEffort } from "./sessionTypes";

interface EffortSpec {
  id: ReasoningEffort;
  label: string;
  chip: string;
  tone: "sig" | "ok" | "warn";
  desc: string;
}

const EFFORT_SPECS: readonly EffortSpec[] = [
  { id: "auto", label: "默认", chip: "", tone: "sig", desc: "跟随模型默认（V4.1 Flash 默认深度思考）" },
  { id: "off", label: "关闭", chip: "关思考", tone: "ok", desc: "跳过思考链直出回复，延迟最低" },
  { id: "low", label: "低", chip: "低思考", tone: "ok", desc: "轻度思考，适合常规配置查询" },
  { id: "high", label: "高", chip: "高思考", tone: "sig", desc: "深度思考，适合崩溃与模组排冲" },
  { id: "max", label: "极致", chip: "极致", tone: "warn", desc: "DeepSeek V4 最高推理预算" },
];

function hostOf(url: string): string {
  try { return new URL(url).host; }
  catch { return url; }
}

function isLocalProfile(p: AiProfileSafeView): boolean {
  return /localhost|127\.0\.0\.1|\[::1\]|0\.0\.0\.0|ollama/i.test(`${p.base_url} ${p.model_id}`);
}

export function ModelPicker({
  profiles, value, effort, disabled, onChange, onEffort, onConfigure,
}: {
  profiles: AiProfileSafeView[];
  value?: string;
  effort: ReasoningEffort;
  disabled?: boolean;
  onChange: (profileId: string) => void;
  onEffort: (effort: ReasoningEffort) => void;
  onConfigure: () => void;
}) {
  const [open, setOpen] = useState(false);
  const [focusIdx, setFocusIdx] = useState(0);
  const rootRef = useRef<HTMLDivElement>(null);
  const triggerRef = useRef<HTMLButtonElement>(null);
  const menuRef = useRef<HTMLDivElement>(null);
  const menuId = useId();

  const currentIdx = Math.max(0, profiles.findIndex((p) => p.id === value));
  const current = profiles[currentIdx] ?? profiles[0];
  const currentEffort = EFFORT_SPECS.find((item) => item.id === effort) ?? EFFORT_SPECS[0];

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
    items?.[Math.min(focusIdx, Math.max(0, profiles.length - 1))]?.focus();
  }, [open, focusIdx, profiles.length]);

  if (!current) {
    return <button type="button" className="a-model-trigger empty" onClick={onConfigure}>
      <span className="a-model-dot warn" aria-hidden="true" />
      <span className="a-model-name">配置模型…</span>
    </button>;
  }

  const currentLocal = isLocalProfile(current);
  const currentDotTone = currentLocal ? "ok" : current.has_api_key ? "sig" : "warn";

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
      setFocusIdx((i) => (i + 1) % profiles.length);
    } else if (e.key === "ArrowUp") {
      e.preventDefault();
      setFocusIdx((i) => (i - 1 + profiles.length) % profiles.length);
    }
  }

  return <div ref={rootRef} className={`a-model-picker${open ? " open" : ""}`} onKeyDown={handleKeyDown}>
    <button ref={triggerRef} type="button" className="a-model-trigger" disabled={disabled}
      aria-label={`切换模型与思考深度，当前 ${current.name} · 思考${currentEffort.label}`}
      aria-haspopup="dialog" aria-expanded={open} aria-controls={open ? menuId : undefined}
      title={`${current.name}（${current.model_id} · ${formatContextWindow(current.context_window)} · 思考：${currentEffort.label}）`}
      onClick={toggle}>
      <span className={`a-model-dot ${currentDotTone}`} aria-hidden="true" />
      <span className="a-model-name">{current.name}</span>
      <span className="a-model-ctx mono">{formatContextWindow(current.context_window)}</span>
      {currentEffort.chip && (
        <span className={`a-model-eff ${currentEffort.tone}`}>{currentEffort.chip}</span>
      )}
      <svg className="a-model-chev" viewBox="0 0 10 6" aria-hidden="true">
        <path fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinecap="square" d="M1.5 4.8 5 1.4l3.5 3.4" />
      </svg>
    </button>

    {open && <div ref={menuRef} id={menuId} className="a-model-menu" role="dialog" aria-label="模型与思考深度">
      <div className="a-model-head">
        <span>切换模型</span>
        <span className="mono">{profiles.length}</span>
      </div>
      <div className="a-model-list scroll" role="listbox" aria-label="可用模型档案">
        {profiles.map((p) => {
          const sel = p.id === current.id;
          const local = isLocalProfile(p);
          const thinks = p.reasoning_replay_policy === "preserve_across_turns_with_tools";
          return <button key={p.id} type="button" role="option" aria-selected={sel} tabIndex={-1}
            className={`a-model-opt${sel ? " sel" : ""}`}
            onClick={() => { onChange(p.id); setOpen(false); triggerRef.current?.focus(); }}>
            <div className="a-model-opt-top">
              <span className={`a-model-dot ${local ? "ok" : p.has_api_key ? "sig" : "warn"}`} aria-hidden="true" />
              <strong>{p.name}</strong>
              {sel && <span className="a-model-check" aria-hidden="true">✓</span>}
              <span className="a-model-badges">
                <span className="a-model-badge mono">{formatContextWindow(p.context_window)}</span>
                {thinks && <span className="a-model-badge sig">思考</span>}
                {local && <span className="a-model-badge ok">本地</span>}
                {!local && !p.has_api_key && <span className="a-model-badge warn">未配密钥</span>}
              </span>
            </div>
            <div className="a-model-opt-sub mono">
              <span>{p.model_id}</span>
              <span>{hostOf(p.base_url)}</span>
            </div>
          </button>;
        })}
      </div>

      <div className="a-model-effort-sec">
        <div className="a-model-effort-head">
          <span>思考深度</span>
          <small>{currentEffort.desc}</small>
        </div>
        <div className="a-effort-seg" role="radiogroup" aria-label="思考深度">
          {EFFORT_SPECS.map((item) => {
            const active = item.id === effort;
            return <button key={item.id} type="button" role="radio" aria-checked={active}
              className={`a-effort-seg-btn${active ? ` sel tone-${item.tone}` : ""}`}
              title={item.desc}
              onClick={() => onEffort(item.id)}>
              {item.label}
            </button>;
          })}
        </div>
        <div className="a-model-effort-note">会话内保持同一深度可最大化前缀缓存命中率</div>
      </div>

      <button type="button" className="a-model-foot" onClick={() => { setOpen(false); onConfigure(); }}>
        <span>模型设置</span>
        <span className="mono">→</span>
      </button>
    </div>}
  </div>;
}
