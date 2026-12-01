//! 展示原版本的收尾结果，仅提供适用于当前安装单的恢复与启动操作。
import { useAppActions } from "@/state/store";
import { installMatchedJava, resumeCoreInstall, retryFailedCompanions } from "./installTracker";
import { javaLabel, outcomeSummary, type InstallPlanOutcome } from "./installPlan";

interface Props {
  outcome: InstallPlanOutcome;
  paused: boolean;
  checking: boolean;
  checkJava: () => void;
  launching: boolean;
  launch: (id: string) => Promise<void>;
}

export function InstallPlanStatus({ outcome, paused, checking, checkJava, launching, launch }: Props) {
  const { refreshAll, pushToast, setSelectedInstanceId, navigate } = useAppActions();
  const { instanceId, javaPlan, javaStatus, coreStatus, companions } = outcome;
  const options = {
    instanceId, refreshAll,
    onToast: (tone: "info" | "success" | "error", message: string) => pushToast({ tone, message }),
  };
  const completedCore = coreStatus === "done";
  const missingMods = companions.filter((item) => item.status !== "installed");
  const ready = outcome.status === "ready" && !checking;
  const summary = checking && completedCore && outcome.status !== "cancelled" ? "核心已装 · 正在核对 Java…" : outcomeSummary(outcome);
  const continuePlan = !completedCore || outcome.status === "cancelled";
  return <>
    <div className={`dl-outcome-row ${ready ? "good" : outcome.status === "error" ? "bad" : ""}`} role="status">
      <span className="micro" title={summary}>{summary}</span>
    </div>
    {completedCore && missingMods.length > 0 && <ul className="dl-plan-issues">
      {missingMods.map((item) => <li key={item.slug}><b>{item.name}</b> · {item.errorMessage || (item.status === "cancelled" ? "已取消" : "待安装")}</li>)}
    </ul>}
    {completedCore && javaStatus === "missing_rosetta" && javaPlan?.rosetta.install_command &&
      <p className="dl-rosetta-command">请在终端安装 Rosetta 2，完成后重新检测。<code>{javaPlan.rosetta.install_command}</code></p>}
    <div className="dl-plan-actions">
      {ready && <button type="button" className="cta" disabled={launching}
        onClick={() => void launch(instanceId)}>{launching ? "正在启动…" : "立即启动"}</button>}
      {continuePlan && <button type="button" className="btn" disabled={!completedCore && paused}
        onClick={() => void resumeCoreInstall(options)}>继续此版本安装</button>}
      {completedCore && javaStatus === "missing_java" && javaPlan && <button type="button" className="btn" disabled={checking}
        onClick={() => void installMatchedJava(options)}>一键安装 {javaLabel(javaPlan)}</button>}
      {completedCore && (!javaPlan || javaStatus === "missing_rosetta") && <button type="button" className="btn"
        disabled={checking} onClick={checkJava}>重新检测 Java</button>}
      {completedCore && missingMods.length > 0 && <button type="button" className="btn"
        onClick={() => void retryFailedCompanions(options)}>仅重试失败模组</button>}
      <button type="button" className="btn" onClick={() => { setSelectedInstanceId(instanceId); navigate("versions"); }}>管理版本</button>
    </div>
  </>;
}
