//! 全局新构成主义通知队列：支持多条平滑堆叠、悬停暂停倒计时、可点击关闭与结构化错误一键复制。
import { memo, useCallback, useEffect, useRef, useState } from "react";
import { dmcCall, toDmcError } from "@/api/dmc";
import { useAppActions, useAppSelector } from "@/state/store";
import type { ToastItem } from "@/state/types";

const MAX_VISIBLE = 3;
const EXIT_MS = 150;

function durationFor(toast: ToastItem): number {
  return toast.tone === "error" ? 9_000 : 4_200;
}

function ToastIcon({ tone }: { tone: ToastItem["tone"] }) {
  if (tone === "success") {
    return (
      <svg viewBox="0 0 16 16" fill="none" stroke="currentColor" strokeWidth="2.1" strokeLinecap="square" aria-hidden="true">
        <path d="M3 8.4 6.4 11.8 13 4.6" />
      </svg>
    );
  }
  if (tone === "error") {
    return (
      <svg viewBox="0 0 16 16" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="square" aria-hidden="true">
        <path d="M8 3.2v5.8" />
        <rect x="7.1" y="11.4" width="1.8" height="1.8" fill="currentColor" stroke="none" />
      </svg>
    );
  }
  return (
    <svg viewBox="0 0 16 16" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="square" aria-hidden="true">
      <rect x="7.1" y="3" width="1.8" height="1.8" fill="currentColor" stroke="none" />
      <path d="M8 6.8v6" />
    </svg>
  );
}

interface ToastCardProps {
  toast: ToastItem;
  downloading: boolean;
  onRetry: (id: number) => void;
  onDismiss: (id: number) => void;
}

const ToastCard = memo(function ToastCard({ toast, downloading, onRetry, onDismiss }: ToastCardProps) {
  const canRetry = toast.tone === "error" && (toast.retryAction === "authlib_injector"
    || toast.error?.hint?.includes("retry_action=authlib_injector"));
  const hint = toast.error?.hint?.replace("retry_action=authlib_injector", "").trim();
  const totalMs = durationFor(toast);
  const [hovered, setPaused] = useState(false);
  const [leaving, setLeaving] = useState(false);
  const [copied, setCopied] = useState(false);
  const paused = hovered || Boolean(canRetry && downloading);
  const remainingRef = useRef(totalMs);
  const startedAtRef = useRef<number | null>(null);
  const dismissTimer = useRef<number | null>(null);
  const exitTimer = useRef<number | null>(null);
  const copyTimer = useRef<number | null>(null);
  const mountGenRef = useRef(0);

  const beginDismiss = useCallback(() => {
    if (leaving) return;
    setLeaving(true);
    if (dismissTimer.current) {
      window.clearTimeout(dismissTimer.current);
      dismissTimer.current = null;
    }
    exitTimer.current = window.setTimeout(() => onDismiss(toast.id), EXIT_MS);
  }, [leaving, onDismiss, toast.id]);

  useEffect(() => {
    if (leaving) return;
    if (paused) {
      if (startedAtRef.current !== null) {
        remainingRef.current = Math.max(250, remainingRef.current - (performance.now() - startedAtRef.current));
        startedAtRef.current = null;
      }
      if (dismissTimer.current) {
        window.clearTimeout(dismissTimer.current);
        dismissTimer.current = null;
      }
      return;
    }
    startedAtRef.current = performance.now();
    dismissTimer.current = window.setTimeout(beginDismiss, remainingRef.current);
    return () => {
      if (dismissTimer.current) {
        window.clearTimeout(dismissTimer.current);
        dismissTimer.current = null;
      }
    };
  }, [paused, leaving, beginDismiss]);

  useEffect(() => {
    const gen = mountGenRef.current + 1;
    mountGenRef.current = gen;
    return () => {
      mountGenRef.current = gen + 1;
      if (dismissTimer.current) window.clearTimeout(dismissTimer.current);
      if (exitTimer.current) window.clearTimeout(exitTimer.current);
      if (copyTimer.current) window.clearTimeout(copyTimer.current);
    };
  }, []);

  function copyDetails() {
    if (!toast.error) return;
    const gen = mountGenRef.current;
    const text = [toast.message, toast.error.code, toast.error.message, toast.error.hint].filter(Boolean).join("\n");
    void navigator.clipboard.writeText(text).then(() => {
      if (mountGenRef.current !== gen) return;
      setCopied(true);
      if (copyTimer.current) window.clearTimeout(copyTimer.current);
      copyTimer.current = window.setTimeout(() => {
        copyTimer.current = null;
        if (mountGenRef.current === gen) setCopied(false);
      }, 1800);
    }).catch(() => undefined);
  }

  const toneClass = toast.tone === "error" ? "bad" : toast.tone === "success" ? "good" : "info";
  return (
    <div
      className={`toast-card ${toneClass}${paused ? " is-paused" : ""}${leaving ? " is-leaving" : ""}`}
      role={toast.tone === "error" ? "alert" : "status"}
      onMouseEnter={() => setPaused(true)}
      onMouseLeave={() => setPaused(false)}
      onFocus={() => setPaused(true)}
      onBlur={(event) => {
        if (!event.currentTarget.contains(event.relatedTarget)) setPaused(false);
      }}
    >
      <span className="toast-ico"><ToastIcon tone={toast.tone} /></span>
      <div className="toast-body">
        <div className="toast-head">
          <b className="toast-msg">{toast.message}</b>
          <div className="toast-actions">
            {canRetry && <button type="button" className="toast-copy" disabled={downloading || leaving}
              onClick={() => onRetry(toast.id)}>{downloading ? "下载中…" : "重试组件下载"}</button>}
            {toast.error && (
              <button type="button" className="toast-copy" onClick={copyDetails}>
                {copied ? "已复制" : "复制"}
              </button>
            )}
            <button type="button" className="toast-close" aria-label="关闭提示" onClick={beginDismiss}>
              <svg viewBox="0 0 12 12" fill="none" stroke="currentColor" strokeWidth="1.6" aria-hidden="true">
                <path d="M2.2 2.2 9.8 9.8M9.8 2.2 2.2 9.8" />
              </svg>
            </button>
          </div>
        </div>
        {toast.error && (
          <div className="toast-details">
            <code>{toast.error.code}</code>
            <p>{toast.error.message}</p>
            {hint && <p className="toast-hint">{hint}</p>}
          </div>
        )}
      </div>
      <span className="toast-timer" style={{ animationDuration: `${totalMs}ms` }} aria-hidden="true" />
    </div>
  );
});

export const ToastBar = memo(function ToastBar() {
  const toasts = useAppSelector((s) => s.toasts);
  const { dismissToast, pushToast } = useAppActions();
  const lock = useRef(false);
  const [downloading, setDownloading] = useState(false);
  const retry = useCallback(async (id: number) => {
    if (lock.current) return;
    lock.current = true;
    setDownloading(true);
    try {
      await dmcCall("auth.prepare_yggdrasil_injector");
      dismissToast(id);
      pushToast({ tone: "success", message: "外置登录组件已就绪，请重新启动游戏" });
    } catch (failure) {
      dismissToast(id);
      pushToast({ tone: "error", message: "外置登录组件下载失败", error: toDmcError(failure),
        retryAction: "authlib_injector" });
    } finally {
      lock.current = false;
      setDownloading(false);
    }
  }, [dismissToast, pushToast]);
  const visible = toasts.slice(-MAX_VISIBLE).reverse();

  return (
    <div id="feedback" className="toast-stack" aria-live="polite" hidden={!visible.length}>
      {visible.map((toast) => (
        <ToastCard key={toast.id} toast={toast} onDismiss={dismissToast} downloading={downloading} onRetry={retry} />
      ))}
    </div>
  );
});
