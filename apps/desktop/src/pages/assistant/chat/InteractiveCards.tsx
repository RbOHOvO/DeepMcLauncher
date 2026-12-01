/** 渲染基础 Harness 安全反馈卡（L2 确认、隔离副本差异、轮数熔断）。 */
import { useEffect, useRef, useState, type ReactNode } from "react";
import { dmcCall, toDmcError } from "@/api/dmc";
import type { DesktopAiFeedbackEvent, FeedbackDecision } from "@/api/types";
import { TrialObservationCard } from "./TrialObservationCard";
import { useAppActions } from "@/state/store";

type Diff = Extract<DesktopAiFeedbackEvent["card"], { kind: "clone_diff" }>["card"];
const partialWarning = "部分勾选改动未经完整试启动验证";

function CloneDiff({ card, selectedPaths, onChange, disabled }: {
  card: Diff;
  selectedPaths: string[];
  onChange: (paths: string[]) => void;
  disabled: boolean;
}) {
  const [result, setResult] = useState(card);
  const [error, setError] = useState("");
  const revision = useRef(0);
  const entries = result.report.entries;
  const partial = entries.some(({ rel_path }) => !selectedPaths.includes(rel_path));
  const warning = partial ? partialWarning : result.selection.warning_zh;

  function toggle(path: string, checked: boolean) {
    const next = checked ? [...selectedPaths, path] : selectedPaths.filter((item) => item !== path);
    onChange(next);
    setError("");
    const current = ++revision.current;
    void dmcCall<Diff>("ai.evaluate_clone_diff_card", {
      clone_id: card.report.clone_id, selected_paths: next,
    }).then((updated) => {
      if (current === revision.current) setResult(updated);
    }).catch((failure: unknown) => {
      if (current === revision.current) setError(toDmcError(failure).message);
    });
  }

  return <>
    {entries.map((entry) => <label key={entry.rel_path} className="diffrow">
      <input type="checkbox" disabled={disabled} checked={selectedPaths.includes(entry.rel_path)}
        onChange={(event) => toggle(entry.rel_path, event.currentTarget.checked)} />
      <code>{entry.rel_path}</code>
      <small>{({ added: "新增", modified: "修改", deleted: "删除" })[entry.kind]}</small>
      {entry.conflicts_with_formal && <small className="a-conflict">与正式版本冲突</small>}
    </label>)}
    {warning && <p className="notice amber" role="status">{warning}</p>}
    {error && <p className="notice bad" role="status">{error}</p>}
  </>;
}

export function InteractiveCards({ request }: { request: DesktopAiFeedbackEvent }) {
  const { replyToAiFeedback } = useAppActions();
  const [busy, setBusy] = useState(false);
  const [status, setStatus] = useState("");
  const [paths, setPaths] = useState(() => request.card.kind === "clone_diff" ? request.card.card.selection.selected_paths : []);
  const aliveRef = useRef(true);
  useEffect(() => {
    aliveRef.current = true;
    return () => { aliveRef.current = false; };
  }, []);
  const { card: payload } = request;
  let title: string;
  let body: ReactNode;
  let approve = "批准";
  let deny = "拒绝";
  let allowApproval = true;

  switch (payload.kind) {
    case "trial_observation":
      return <TrialObservationCard requestId={request.request_id} trial={payload.card} />;
    case "approval":
      title = "操作确认";
      body = <><code>{payload.card.tool_name}</code><p>{payload.card.target_summary}</p><small>{payload.card.risk_summary}</small></>;
      break;
    case "clone_diff":
      title = "隔离副本变更";
      body = <CloneDiff card={payload.card} selectedPaths={paths} onChange={setPaths} disabled={busy} />;
      approve = "应用所选改动";
      allowApproval = paths.length > 0;
      break;
    case "circuit_breaker":
      title = "工具执行已暂停";
      body = <p>{payload.card.message}</p>;
      approve = `继续 ${payload.card.extra_turns ?? 0} 轮`;
      deny = "停止";
      allowApproval = (payload.card.extra_turns ?? 0) > 0;
      break;
    default:
      title = payload.card.title || "确认继续";
      body = <ol>{payload.card.steps.map((step, index) => <li key={index}>{step}</li>)}</ol>;
      break;
  }

  async function reply(decision: FeedbackDecision) {
    setBusy(true);
    setStatus("");
    try {
      const accepted = await replyToAiFeedback(request.request_id, decision,
        payload.kind === "clone_diff" && decision === "approved" ? paths : undefined);
      if (aliveRef.current && !accepted) setStatus("此反馈请求已结束或已过期。");
    } catch (failure) { if (aliveRef.current) setStatus(toDmcError(failure).message); }
    finally { if (aliveRef.current) setBusy(false); }
  }

  return <section className={`diffbox a-feedback${payload.kind === "clone_diff" ? " warn" : ""}`}
    aria-label={title}>
    <div className="diff-head"><strong>{title}</strong></div>
    <div className="a-feedback-body">{body}</div>
    <div className="a-inline-actions">
      <button type="button" className="btn" disabled={busy} onClick={() => void reply("denied")}>{deny}</button>
      {allowApproval && <button type="button" className="cta" disabled={busy}
        onClick={() => void reply("approved")}>{approve}</button>}
    </div>
    {status && <small role="status">{status}</small>}
  </section>;
}
