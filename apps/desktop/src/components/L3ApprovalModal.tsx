/** 以宿主剩余时限呈现 L3 极危审批、精确文本确认和焦点陷阱。 */
import { useCallback, useLayoutEffect, useRef, useState, type KeyboardEvent } from "react";
import { resolveL3Approval, toDmcError } from "@/api/dmc";
import type { L3Decision } from "@/api/types";
import { useAppStore } from "@/state/store";
import type { PendingL3 } from "@/state/types";

const L3_SECONDS = 60;
const commands: Record<string, string> = {
  "config.update": "更改游戏数据目录",
  "instance.delete": "删除版本",
  "instance.import": "导入本地整合包",
  "saves.delete": "删除存档",
  "saves.restore": "还原存档",
  "mc.launch": "使用自定义参数启动游戏",
  "mc.export_script": "导出启动脚本",
  "crash.export_bundle": "导出崩溃报告",
};

interface ApprovalDialogProps {
  request: PendingL3;
  left: number;
  submit: (id: string, decision: L3Decision) => Promise<void>;
}

function ApprovalDialog({ request, left, submit }: ApprovalDialogProps) {
  const dialog = useRef<HTMLElement>(null);
  const input = useRef<HTMLInputElement | HTMLTextAreaElement>(null);
  const [entered, setEntered] = useState("");
  const [busy, setBusy] = useState(false);
  const [failure, setFailure] = useState("");
  const title = Object.hasOwn(commands, request.command) ? commands[request.command] : request.command;

  useLayoutEffect(() => {
    const previous = document.activeElement;
    input.current?.focus();
    return () => {
      queueMicrotask(() => {
        if (previous instanceof HTMLElement && previous.isConnected && !previous.closest("[inert]")
          && !document.activeElement?.closest("#l3-modal")) previous.focus({ preventScroll: true });
      });
    };
  }, []);

  async function decide(decision: L3Decision) {
    if (busy || performance.now() >= request.deadline) return;
    if (decision === "Approved" && entered !== request.target_summary) return;
    setBusy(true);
    setFailure("");
    dialog.current?.focus({ preventScroll: true });
    try {
      await submit(request.request_id, decision);
    } catch (error) {
      setFailure(toDmcError(error).message);
      input.current?.focus();
    } finally {
      setBusy(false);
    }
  }

  function handleKeys(event: KeyboardEvent<HTMLElement>) {
    if (event.key === "Escape" && event.nativeEvent.isTrusted) {
      event.preventDefault();
      void decide("Denied");
    }
    if (event.key !== "Tab") return;
    const focusable = dialog.current?.querySelectorAll<HTMLElement>("input:not(:disabled),textarea:not(:disabled),button:not(:disabled)");
    const first = focusable?.[0] ?? dialog.current;
    const last = focusable?.[focusable.length - 1] ?? dialog.current;
    if (event.shiftKey && (document.activeElement === first || document.activeElement === dialog.current)) {
      event.preventDefault();
      last?.focus();
    } else if (!event.shiftKey && (document.activeElement === last || document.activeElement === dialog.current)) {
      event.preventDefault();
      first?.focus();
    }
  }

  const locked = busy || left <= 0;
  const field = {
    id: "l3-input", autoComplete: "off", spellCheck: false, value: entered, readOnly: locked,
  };

  return (
    <section ref={dialog} id="l3-modal" role="alertdialog" aria-modal="true" aria-labelledby="l3-title"
      aria-describedby="l3-risk l3-target" tabIndex={-1} onKeyDown={handleKeys}>
      <div className="bar mono bad"><b>L3 / 本地确认</b><span>nonce　{request.request_id}</span></div>
      <h2 id="l3-title">{title}</h2>
      <p id="l3-risk">{request.risk_summary}</p>
      <p id="l3-target" className="target">{request.target_summary}</p>
      <label htmlFor="l3-input">请输入上方完整目标</label>
      {request.target_summary.includes("\n") ? (
        <textarea {...field} ref={(node) => { input.current = node; }} rows={3}
          onChange={(event) => setEntered(event.currentTarget.value)} />
      ) : (
        <input {...field} ref={(node) => { input.current = node; }}
          onChange={(event) => setEntered(event.currentTarget.value)} />
      )}
      <div className="bar mono">
        <span id="l3-status" role="status">{failure || (left <= 0 ? "确认已过期" : "等待确认")}</span>
        <output id="l3-time" aria-label="剩余时间" aria-live="off">{Math.ceil(left / 1000)}s</output>
      </div>
      <div className="deadline" aria-hidden="true"><i style={{ width: `${left / (L3_SECONDS * 10)}%` }} /></div>
      <footer>
        <button type="button" className="btn" disabled={locked}
          onClick={(event) => { if (event.nativeEvent.isTrusted) void decide("Denied"); }}>取消</button>
        <button type="button" className="btn danger" disabled={locked || entered !== request.target_summary}
          onClick={(event) => { if (event.nativeEvent.isTrusted) void decide("Approved"); }}>确认{title}</button>
      </footer>
    </section>
  );
}

export function L3ApprovalModal() {
  const { state: { pendingL3 }, dismissL3, pushToast } = useAppStore();
  const inFlight = useRef(new Set<string>());
  const [now, setNow] = useState(() => performance.now());
  const request = pendingL3[0];

  const submit = useCallback(async (id: string, decision: L3Decision) => {
    if (inFlight.current.has(id)) return;
    inFlight.current.add(id);
    try {
      const handled = await resolveL3Approval(id, decision);
      dismissL3(id);
      if (!handled && decision !== "Timeout") pushToast({ tone: "info", message: "该审批已关闭。" });
    } catch (error) {
      if (decision !== "Timeout") throw error;
      dismissL3(id);
      pushToast({ tone: "error", message: "提交审批超时状态失败", error: toDmcError(error) });
    } finally {
      inFlight.current.delete(id);
    }
  }, [dismissL3, pushToast]);

  useLayoutEffect(() => {
    if (!pendingL3.length) return;
    const tick = () => {
      const time = performance.now();
      setNow(time);
      for (const item of pendingL3) {
        if (item.deadline <= time) void submit(item.request_id, "Timeout");
      }
    };
    tick();
    const clock = setInterval(tick, 100);
    document.addEventListener("visibilitychange", tick);
    return () => {
      clearInterval(clock);
      document.removeEventListener("visibilitychange", tick);
    };
  }, [pendingL3, submit]);

  return (
    <div id="l3-layer" hidden={!request}>
      {request && <ApprovalDialog key={request.request_id} request={request}
        left={Math.max(0, Math.min(L3_SECONDS * 1000, request.deadline - now))} submit={submit} />}
    </div>
  );
}
