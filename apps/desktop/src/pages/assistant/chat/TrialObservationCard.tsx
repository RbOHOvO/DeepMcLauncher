/** 收集玩家对当前副本试启动结果的观察。 */
import { useState } from "react";
import { toDmcError } from "@/api/dmc";
import type { TrialChoice, TrialObservationEvent } from "@/api/eventTypes";
import { useAppActions } from "@/state/store";

const labels: Record<TrialChoice, string> = {
  reproduced: "问题复现", not_reproduced: "未复现 / 正常", inconclusive: "无法确定",
};

export function TrialObservationCard({ requestId, trial }: {
  requestId: string; trial: TrialObservationEvent["card"]["card"];
}) {
  const { replyToAiFeedback, pushToast } = useAppActions();
  const [busy, setBusy] = useState(false);
  const [receipt, setReceipt] = useState("");
  const [error, setError] = useState("");
  async function submit(choice: TrialChoice) {
    setBusy(true);
    setError("");
    try {
      const accepted = await replyToAiFeedback(requestId, "approved", [choice]);
      const message = accepted ? "已提交试运行观察：" + labels[choice] : "此试运行反馈已结束。";
      setReceipt(message);
      if (accepted) pushToast({ tone: "success", message });
    } catch (failure) { setError(toDmcError(failure).message); }
    finally { setBusy(false); }
  }

  return <section className="diffbox a-feedback" aria-label="试运行观察">
    <div className="diff-head"><strong>试运行观察</strong></div>
    <p>这次副本试运行是否复现了原问题？</p>
    <small className="mono">{trial.trial_run_id}</small>
    {receipt ? <p role="status">{receipt}</p> : <div className="a-inline-actions">
      {trial.choices.map((choice) => <button type="button" key={choice} className="btn" disabled={busy}
        onClick={() => void submit(choice)}>{labels[choice]}</button>)}
    </div>}
    {error && <p className="notice bad" role="alert">{error}</p>}
  </section>;
}
