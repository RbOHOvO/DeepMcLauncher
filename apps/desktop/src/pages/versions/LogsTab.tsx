//! 运行选择、虚拟日志窗口、离线诊断与经 L3 审批的脱敏日志包导出。
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { dmcCall, toDmcError } from "@/api/dmc";
import { HostPathButton } from "@/components/HostPathButton";
import type { CrashReport, InstanceRecord } from "@/api/types";
import { CrashActionButtons } from "@/components/CrashDiagnosisCard";
import { SwSelect } from "@/components/SwSelect";
import { RunLogOutput } from "./RunLogOutput";
import type { LogLevel } from "@/state/logWindow";
import { logReadKey } from "@/state/dataCache";
import { useAppActions, useAppSelector } from "@/state/store";
import { MAX_LOG_LINES } from "@/state/types";
import { crashRepairRequest, useCrashRepairAvailable } from "./crashActions";
import { approvalLabel } from "./FileStatus";
import { useOperation, useQuery } from "./operations";
import { analyzeRunCrash, formatRunLabel, recentRuns, type RunLogResult } from "./runHistory";

const allLevels = (["ALL", "INFO", "WARN", "ERROR"] as const).map((value) => ({ value, label: value === "ALL" ? "全部级别" : value }));
const windows = /Windows/i.test(navigator.userAgent);
const pathExample = windows ? "C:\\Users\\your-name\\Desktop\\crash.zip"
  : /Mac/i.test(navigator.userAgent) ? "/Users/your-name/Desktop/crash.zip" : "/home/your-name/crash.zip";

function exportPathError(path: string): string {
  if (!path) return "";
  if (path.startsWith("~/") || path.startsWith("~\\")) {
    return "请把 ~ 换成用户目录的完整路径。";
  }
  const absolute = windows ? /^(?:[a-z]:[\\/]|[\\/]{2}[^\\/]+[\\/][^\\/]+[\\/])/i.test(path) : path.startsWith("/");
  const file = (windows ? path.split(/[\\/]/) : path.split("/")).at(-1) ?? "";
  if (!absolute || path.includes("\0") || file.length <= 4 || !/\.zip$/i.test(file)) {
    return "请输入带 .zip 文件名的完整绝对路径。";
  }
  return "";
}

interface Diagnosis {
  runId: string;
  loading: boolean;
  report?: CrashReport;
  error?: string;
}

export default function LogsTab({ instance, active }: { instance: InstanceRecord; active: boolean }) {
  const runningInstances = useAppSelector((s) => s.runningInstances);
  const versionTabIntent = useAppSelector((s) => s.versionTabIntent);
  const { pushToast, openCrashRepairInAssistant } = useAppActions();
  const instanceId = instance.id;
  const { liveRuns, records } = useMemo(() => ({
    liveRuns: runningInstances.filter((run) => run.instance_id === instanceId),
    records: recentRuns(instanceId),
  }), [instanceId, runningInstances]);
  const liveIds = new Set(liveRuns.map((item) => item.run_id));
  const latest = liveRuns.at(-1)?.run_id ?? records[0]?.runId ?? "";
  const [selected, setSelected] = useState("");
  const [level, setLevel] = useState<LogLevel>("ALL");
  const [diagnosis, setDiagnosis] = useState<Diagnosis>();
  const request = useRef(0);
  const [exportOpen, setExportOpen] = useState(false);
  const [zip, setZip] = useState("");
  const { busy, error, run } = useOperation();
  const logIntent = versionTabIntent?.instanceId === instanceId && versionTabIntent.tabIndex === 5
    ? versionTabIntent : null;
  const runId = selected || latest;
  const live = liveIds.has(runId);
  const activeDiagnosis = diagnosis?.runId === runId ? diagnosis : undefined;
  const report = activeDiagnosis?.report;
  const canRepair = useCrashRepairAvailable(Boolean(runId && report));
  const choices = [...new Set([latest, ...records.map((item) => item.runId), ...liveIds, runId])]
    .filter(Boolean).map((value, index) => ({
      value,
      label: formatRunLabel(records.find((item) => item.runId === value) ?? { runId: value, startedAt: 0 },
        index, liveIds.has(value)),
    }));

  const analyze = useCallback(async (id: string, force = false) => {
    const nonce = ++request.current;
    setDiagnosis({ runId: id, loading: true });
    try {
      const exitCode = recentRuns(instanceId).find((entry) => entry.runId === id)?.exitCode;
      const result = await analyzeRunCrash(instanceId, id || undefined, exitCode, force);
      if (request.current === nonce) setDiagnosis({ runId: id, report: result, loading: false });
    } catch (failure) {
      const message = toDmcError(failure).message.replaceAll("实例", "版本");
      if (request.current === nonce) setDiagnosis({ runId: id, error: `崩溃分析失败 · ${message}`, loading: false });
    }
  }, [instanceId]);

  useEffect(() => {
    if (!logIntent?.runId) return;
    setSelected(logIntent.runId);
    void analyze(logIntent.runId);
  }, [logIntent, analyze]);

  const params = { instance_id: instanceId, run_id: runId || null };
  const history = useQuery(async () => {
    if (!runId) return undefined;
    return dmcCall<RunLogResult>("log.read", { ...params, tail_lines: MAX_LOG_LINES });
  }, runId ? logReadKey(instanceId, runId) : null);

  const disabled = Boolean(busy);
  const path = zip.trim();
  const pathError = exportPathError(path);
  const validExportPath = Boolean(path && !pathError);

  return <>
    <div className="section-bar">
      <h3>游戏运行日志</h3>
      <div className="tools">
        {choices.length > 0 && <SwSelect value={runId} label="选择启动记录" variant="inline"
          options={choices} onChange={setSelected} />}
        <SwSelect value={level} label="筛选日志类型" onChange={setLevel} options={allLevels} variant="inline" />
        <button type="button" className="btn" disabled={activeDiagnosis?.loading}
          onClick={() => void analyze(runId, true)}>崩溃分析</button>
        <button type="button" className="btn" disabled={disabled} aria-expanded={exportOpen}
          onClick={() => setExportOpen((prev) => !prev)}>导出日志包</button>
      </div>
    </div>
    {exportOpen && <form className="v-export-drawer" onSubmit={(event) => {
      event.preventDefault();
      if (!validExportPath) return;
      void run(approvalLabel, async () => {
        const result = await dmcCall<{ output_zip_path: string; file_count: number }>("crash.export_bundle", {
          ...params, output_zip_path: path, exit_code: records.find((item) => item.runId === runId)?.exitCode,
        });
        setExportOpen(false);
        pushToast({ tone: "success", message: `已导出 ${result.file_count} 个日志文件至 ${result.output_zip_path}` });
      });
    }}>
      <label className="v-export-field">
        <input value={zip} className="v-input-sm" placeholder={pathExample} aria-label="日志包导出路径"
          aria-describedby="crash-export-path-hint" aria-invalid={Boolean(pathError)}
          onChange={(event) => setZip(event.target.value)} disabled={disabled} />
        <small id="crash-export-path-hint" className={pathError ? "path-error" : "muted"} aria-live="polite">
          {pathError || "请输入现有目录下的完整 .zip 路径。"}
        </small>
      </label>
      <HostPathButton kind="crash_zip_save" defaultName="deepmc-crash.zip" disabled={disabled}
        onPicked={({ path }) => setZip(path)}>选择保存位置…</HostPathButton>
      <button type="submit" className="btn" disabled={disabled || !validExportPath}>确认导出 .zip</button>
      <button type="button" className="btn" onClick={() => setExportOpen(false)}>取消</button>
    </form>}
    <RunLogOutput active={active} runId={runId} live={live} level={level} history={history}
      busy={busy || (activeDiagnosis?.loading ? "正在分析崩溃证据…" : "")} error={error || activeDiagnosis?.error}>
      {report && <div className="v-crash-report">
        <div className="notice">
          <span>{report.summary_zh}</span>
          <div className="tools">
            {canRepair && <button type="button" className="btn" onClick={() =>
              openCrashRepairInAssistant(crashRepairRequest(instanceId, runId, report.summary_zh))
            }>交给助手在副本中修复</button>}
            <button type="button" className="btn" onClick={() => setDiagnosis(undefined)}>收起</button>
          </div>
        </div>
        {report.findings.map((item) => <details className="flat" key={item.rule_id}>
          <summary><b>{item.title}</b> · {item.summary_zh}</summary>
          <p>{item.detail_zh}</p>
          <CrashActionButtons key={runId} instanceId={instanceId} runId={runId || undefined}
            actions={item.suggested_actions} />
          <pre className="codebox">{item.evidence.join("\n")}</pre>
        </details>)}
        {report.suspect_mods.map((mod) => <details className="flat" key={mod.file_name + mod.mod_id}>
          <summary><b>{mod.confidence_label} · {mod.mod_id}</b> · {mod.file_name} · 命中 {mod.hit_count} 帧</summary>
          <pre className="codebox">{mod.matched_frames.join("\n")}</pre>
        </details>)}
      </div>}
    </RunLogOutput>
  </>;
}
