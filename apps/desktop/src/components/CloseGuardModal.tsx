//! 主窗口关闭时列出在途工作，由玩家决定返回、后台继续或取消退出。
import { useLayoutEffect, useRef, useState } from "react";
import { confirmDesktopClose, toDmcError } from "@/api/dmc";
import type { CloseGuardRequest, DesktopCloseAction } from "@/api/types";
import { useAppActions } from "@/state/store";
import { resolveTaskTitle } from "@/state/taskLabels";

export function CloseGuardModal({ request }: { request: CloseGuardRequest }) {
  const { dismissCloseGuard } = useAppActions();
  const dialog = useRef<HTMLDialogElement>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");

  useLayoutEffect(() => {
    const element = dialog.current;
    element?.showModal();
    return () => element?.close();
  }, []);

  async function confirm(action: DesktopCloseAction) {
    if (busy) return;
    setBusy(true);
    setError("");
    try {
      await confirmDesktopClose(action);
      dismissCloseGuard();
    } catch (failure) {
      setError(toDmcError(failure).message);
      setBusy(false);
    }
  }

  return <dialog ref={dialog} className="close-guard" aria-labelledby="close-guard-title"
    onCancel={(event) => { event.preventDefault(); if (!busy) dismissCloseGuard(); }}>
    <h2 id="close-guard-title">仍有 {request.active_count} 项任务正在执行</h2>
    <ul>{request.labels.map((label, index) => <li key={index}>{resolveTaskTitle({ label })}</li>)}</ul>
    {error && <p className="notice bad" role="alert">{error}</p>}
    <footer>
      <button type="button" className="btn" disabled={busy} onClick={dismissCloseGuard}>返回</button>
      <button type="button" className="btn" disabled={busy}
        onClick={() => void confirm("continue_in_background")}>后台继续</button>
      <button type="button" className="btn danger" disabled={busy}
        onClick={() => void confirm("cancel_and_exit")}>取消任务并退出</button>
    </footer>
  </dialog>;
}
