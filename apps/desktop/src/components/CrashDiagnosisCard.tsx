/** 全局非阻塞崩溃浮卡与日志页共用的离线动作按钮。 */
import { memo, useRef, useState } from "react";
import type { SuggestedAction, SuggestedActionKind } from "@/api/types";
import {
  crashActionButtons, crashRepairRequest, executeCrashAction, useCrashRepairAvailable,
} from "@/pages/versions/crashActions";
import { useAppActions, useAppSelector } from "@/state/store";

export function CrashActionButtons({ instanceId, runId, actions, limit }: {
  instanceId: string;
  runId?: string;
  actions: readonly SuggestedAction[];
  limit?: number;
}) {
  const { openVersionTab, pushToast, refreshAll } = useAppActions();
  const busy = useRef(false);
  const [running, setRunning] = useState<SuggestedActionKind>();
  const buttons = crashActionButtons(actions, limit);
  if (!buttons.length) return null;
  return <div className="crash-action-buttons">
    {buttons.map(({ kind, label_zh }) => <button key={kind} type="button" className="btn"
      disabled={running !== undefined} onClick={() => {
        if (busy.current) return;
        busy.current = true;
        setRunning(kind);
        void executeCrashAction(kind, { instanceId, runId, openVersionTab, pushToast, refreshAll }).finally(() => {
          busy.current = false;
          setRunning(undefined);
        });
      }}>{running === kind ? "正在处理…" : label_zh}</button>)}
  </div>;
}

function CrashDiagnosisCard({ inert }: { inert: boolean }) {
  const alert = useAppSelector((s) => s.crashAlert);
  const { dismissCrashAlert, openVersionTab, openCrashRepairInAssistant } = useAppActions();
  const canRepair = useCrashRepairAvailable(Boolean(alert));
  if (!alert) return null;
  const { instanceId, instanceName, runId, exitCode, loading, report, analyzeError, message } = alert;
  const top = report?.findings[0];
  const summary = report?.summary_zh ?? message ?? "游戏异常退出。";
  return <aside className="crash-diagnosis" inert={inert} aria-labelledby="crash-diagnosis-title">
    <header>
      <h2 id="crash-diagnosis-title">{instanceName} · 崩溃诊断</h2>
      <button type="button" className="btn" aria-label="关闭崩溃诊断" onClick={dismissCrashAlert}>×</button>
    </header>
    <div className="crash-diagnosis-meta mono">
      <span>退出码 {exitCode ?? "未知"}</span><span>运行编号 {runId}</span>
    </div>
    <div className="crash-diagnosis-body" role="status">
      <p>{loading ? "正在分析崩溃证据…" : summary}</p>
      {analyzeError && <p className="crash-diagnosis-error">分析失败 · {analyzeError}</p>}
      {top && <p><strong>{top.title}</strong> · {top.summary_zh}</p>}
    </div>
    {report && <CrashActionButtons key={runId} instanceId={instanceId} runId={runId}
      actions={report.findings.flatMap(({ suggested_actions }) => suggested_actions)} limit={3} />}
    <footer>
      <button type="button" className="btn" onClick={() => {
        openVersionTab(instanceId, 5, runId);
        dismissCrashAlert();
      }}>查看完整日志</button>
      {canRepair && <button type="button" className="btn" onClick={() => {
        openCrashRepairInAssistant(crashRepairRequest(instanceId, runId, summary));
        dismissCrashAlert();
      }}>交给助手在副本中修复</button>}
    </footer>
  </aside>;
}

export default memo(CrashDiagnosisCard);
