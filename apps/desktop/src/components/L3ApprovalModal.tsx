//! 以宿主剩余时限呈现 L3 极危审批、精确文本确认和焦点陷阱。
import { memo, useCallback, useLayoutEffect, useRef, useState, type KeyboardEvent } from "react";
import { resolveL3Approval, toDmcError } from "@/api/dmc";
import type { L3Decision } from "@/api/types";
import { useAppActions, useAppSelector } from "@/state/store";
import type { PendingL3 } from "@/state/types";

const L3_SECONDS = 60;
const commands: Record<string, string> = {
  "config.update": "更改游戏数据目录",
  "instance.delete": "删除版本",
  "instance.remove": "删除版本",
  "instance.import": "导入本地整合包",
  "instance.scan_external_mc": "扫描外部游戏目录",
  "instance.import_external_mc": "迁移外部版本",
  "instance.export": "导出整合包",
  "instance.create_shortcut": "创建桌面快捷方式",
  "content.import_local": "导入本地资源文件",
  "mc.install_instance": "使用自定义 Java 安装核心",
  "mc.verify_instance": "使用自定义 Java 核验核心",
  "mc.change_loader": "使用自定义 Java 变更加载器",
  "saves.delete": "删除存档",
  "saves.remove": "删除存档",
  "saves.overwrite": "覆盖存档",
  "saves.restore": "还原存档",
  "mc.launch": "使用自定义参数启动游戏",
  "mc.export_script": "导出启动脚本",
  "crash.export_bundle": "导出崩溃报告",
};

// 旧版事件缺少显式标志时，与核心的 command_requires_typed_confirmation 一致。
const typedCommands = new Set([
  "instance.delete", "instance.remove", "saves.delete", "saves.remove", "saves.restore", "saves.overwrite",
]);

function requiresTypedConfirmation(request: PendingL3) {
  return request.require_typed_confirmation ?? typedCommands.has(request.command);
}

function targetMatches(request: PendingL3, entered: string) {
  return !requiresTypedConfirmation(request) || (entered.length > 0 && entered === request.target_summary);
}

type HumanDecision = Exclude<L3Decision, "Timeout">;

export function canDecideL3(request: PendingL3, decision: HumanDecision, entered: string, event: Pick<Event, "isTrusted">) {
  return event.isTrusted && performance.now() < request.deadline
    && (decision === "Denied" || targetMatches(request, entered));
}

const channelLabels: Record<string, string> = {
  ai_agent: "AI 助手",
  desktop_ui: "桌面界面",
  local_http_api: "本机 HTTP API",
  offline_cli: "本机命令行",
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
  const requiresTyping = requiresTypedConfirmation(request);
  const matched = targetMatches(request, entered);
  const title = Object.hasOwn(commands, request.command) ? commands[request.command] : request.command;

  useLayoutEffect(() => {
    const previous = document.activeElement;
    (input.current ?? dialog.current)?.focus();
    return () => {
      queueMicrotask(() => {
        if (previous instanceof HTMLElement && previous.isConnected && !previous.closest("[inert]")
          && !document.activeElement?.closest("#l3-modal")) previous.focus({ preventScroll: true });
      });
    };
  }, []);

  async function decide(decision: HumanDecision, event: Event) {
    if (busy || !canDecideL3(request, decision, entered, event)) return;
    setBusy(true);
    setFailure("");
    dialog.current?.focus({ preventScroll: true });
    try {
      await submit(request.request_id, decision);
    } catch (error) {
      setFailure(toDmcError(error).message);
      (input.current ?? dialog.current)?.focus();
    } finally {
      setBusy(false);
    }
  }

  function handleKeys(event: KeyboardEvent<HTMLElement>) {
    if (event.key === "Escape") {
      event.preventDefault();
      void decide("Denied", event.nativeEvent);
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
  const sourceLabel = Object.hasOwn(channelLabels, request.channel) ? channelLabels[request.channel] : request.channel;
  const riskText = request.risk_summary.replaceAll("实例", "版本");
  const field = {
    id: "l3-input", autoComplete: "off", spellCheck: false, value: entered, readOnly: locked,
  };

  let status = requiresTyping && !matched ? "等待核对目标" : "请核对目标后确认";
  if (requiresTyping && matched) status = "已核对一致，可确认执行";
  if (left <= 0) status = "确认已过期";

  return (
    <section ref={dialog} id="l3-modal" role="alertdialog" aria-modal="true" aria-labelledby="l3-title"
      aria-describedby="l3-risk l3-target" tabIndex={-1} onKeyDown={handleKeys}>
      <div className="bar mono bad">
        <b>L3 / 来源：{sourceLabel}</b>
        {request.channel === "ai_agent" && request.origin_session_id &&
          <span title={request.origin_session_id}>会话 {request.origin_session_id.slice(0, 12)}</span>}
        <span title={request.request_id}>nonce　{request.request_id}</span>
      </div>
      <h2 id="l3-title">{title}</h2>
      <p id="l3-risk">{riskText}</p>
      <p id="l3-target" className="target">{request.target_summary}</p>
      {requiresTyping && <>
        <label htmlFor="l3-input">请输入上方完整目标</label>
        {request.target_summary.includes("\n") ? (
          <textarea {...field} ref={(node) => { input.current = node; }} rows={3}
            onChange={(event) => setEntered(event.currentTarget.value)} />
        ) : (
          <input {...field} ref={(node) => { input.current = node; }}
            onChange={(event) => setEntered(event.currentTarget.value)}
            onKeyDown={(event) => {
              if (event.key === "Enter") event.preventDefault();
            }} />
        )}
      </>}
      <div className="bar mono">
        <span id="l3-status" className={!failure && left > 0 && requiresTyping && matched ? "l3-match" : undefined} role="status">
          {failure || status}
        </span>
        <output id="l3-time" aria-label="剩余时间" aria-live="off">{Math.ceil(left / 1000)}s</output>
      </div>
      <div className="deadline" aria-hidden="true"><i style={{ width: `${left / (L3_SECONDS * 10)}%` }} /></div>
      <footer>
        <button type="button" className="btn" disabled={locked}
          onClick={(event) => void decide("Denied", event.nativeEvent)}>取消</button>
        <button type="button" className="btn danger" disabled={locked || !matched}
          onClick={(event) => void decide("Approved", event.nativeEvent)}>{requiresTyping ? `确认${title}` : "确认"}</button>
      </footer>
    </section>
  );
}

export const L3ApprovalModal = memo(function L3ApprovalModal() {
  const pendingL3 = useAppSelector((s) => s.pendingL3);
  const { dismissL3, pushToast } = useAppActions();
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
});
