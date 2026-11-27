/** 精简单行页头游戏运行日志、按需崩溃分析与脱敏诊断包导出（对齐锁定稿 logsView）。 */
import { useEffect, useMemo, useState } from "react";
import { dmcCall } from "@/api/dmc";
import type { InstanceRecord } from "@/api/types";
import { SwSelect } from "@/components/SwSelect";
import { VirtualLogPane } from "@/components/VirtualLogPane";
import { useAppStore } from "@/state/store";
import { MAX_LOG_LINES } from "@/state/types";
import { FileStatus, approvalLabel } from "./FileStatus";
import { useOperation, useQuery } from "./operations";
import { recentRunIds } from "./runHistory";

interface CrashReport {
  summary_zh: string;
  findings: {
    rule_id: string; title: string; summary_zh: string; detail_zh: string;
    evidence: string[]; suggested_actions: { label_zh: string }[];
  }[];
  suspect_mods: {
    mod_id: string; file_name: string; confidence_label: string; hit_count: number; matched_frames: string[];
  }[];
}
const allLevels = ["ALL", "INFO", "WARN", "ERROR"].map((value) => ({ value, label: value === "ALL" ? "全部级别" : value }));

export default function LogsTab({ instance }: { instance: InstanceRecord }) {
  const { state, pushToast } = useAppStore();
  const liveRuns = state.runningInstances.filter((run) => run.instance_id === instance.id);
  const recent = useMemo(() => recentRunIds(instance.id), [instance.id, state.runningInstances]);
  const latest = liveRuns.at(-1)?.run_id ?? recent[0] ?? "";
  const [selected, setSelected] = useState("");
  const [level, setLevel] = useState("ALL");
  const [report, setReport] = useState<CrashReport>();
  const [exportOpen, setExportOpen] = useState(false);
  const [zip, setZip] = useState("");
  const { busy, error, run } = useOperation();

  const runId = selected || latest;
  const live = liveRuns.some((item) => item.run_id === runId);
  const choices = [...new Set([...liveRuns.map((item) => item.run_id), ...recent, runId])].filter(Boolean);
  useEffect(() => { if (latest) setSelected((id) => id || latest); }, [latest]);

  const params = { instance_id: instance.id, run_id: runId || null };
  const history = useQuery(async () => {
    if (!runId) return undefined;
    return dmcCall<{ lines: string[] }>("log.read", { ...params, tail_lines: MAX_LOG_LINES });
  }, [instance.id, runId, live], runId ? `log.read:${instance.id}:${runId}` : undefined);

  const buffer = (live || history.data) ? state.logsByRun.get(runId) : undefined;
  const lines = live && buffer?.lines.length ? buffer.lines : history.data?.lines ?? buffer?.lines ?? [];
  const visible = useMemo(() => {
    const filter = level === "ALL" ? null : new RegExp(`\\b${level}\\b`, "i");
    return {
      lines: (filter ? lines.filter((line) => filter.test(line)) : lines).slice(-MAX_LOG_LINES),
      seq: buffer?.seq ?? 0,
      droppedFrames: buffer?.droppedFrames ?? 0,
    };
  }, [lines, level, buffer]);

  const disabled = Boolean(busy);
  const approvedPath = /^(?:\/|[a-z]:[\\/]|\\\\)/i.test(zip.trim()) && /\.zip$/i.test(zip.trim());

  return <>
    <div className="section-bar">
      <h3>游戏运行日志</h3>
      <div className="tools">
        {choices.length > 0 && <SwSelect value={runId} label="选择启动记录" variant="inline"
          options={choices.map((value, i) => ({ value, label: i === 0 ? "最近一次启动" : value }))}
          onChange={setSelected} />}
        <SwSelect value={level} label="筛选日志类型" onChange={setLevel} options={allLevels} variant="inline" />
        <button type="button" className="btn" disabled={disabled} onClick={() => void run("正在分析崩溃证据…", async () => {
          setReport(await dmcCall<CrashReport>("crash.analyze", params));
        })}>崩溃分析</button>
        <button type="button" className="btn" disabled={disabled} aria-expanded={exportOpen}
          onClick={() => setExportOpen((prev) => !prev)}>导出日志包</button>
      </div>
    </div>
    {exportOpen && <form className="v-export-drawer" onSubmit={(event) => {
      event.preventDefault();
      void run(approvalLabel, async () => {
        const result = await dmcCall<{ output_zip_path: string; file_count: number }>("crash.export_bundle", {
          ...params, output_zip_path: zip.trim(),
        });
        setExportOpen(false);
        pushToast({ tone: "success", message: `已导出 ${result.file_count} 个日志文件至 ${result.output_zip_path}` });
      });
    }}>
      <input value={zip} className="v-input-sm" placeholder="输入导出路径（例如 ~/Desktop/crash.zip）"
        onChange={(event) => setZip(event.target.value)} disabled={disabled} />
      <button type="submit" className="btn" disabled={disabled || !approvedPath}>确认导出 .zip</button>
      <button type="button" className="btn" onClick={() => setExportOpen(false)}>取消</button>
    </form>}
    <FileStatus busy={busy || (history.loading && !buffer ? "正在读取日志…" : "")} error={error || (!live || !buffer ? history.error : "")} />
    <div className="scroll fillcol">
      {report && <div className="v-crash-report">
        <div className="notice">
          <span>{report.summary_zh}</span>
          <div className="tools"><button type="button" className="btn" onClick={() => setReport(undefined)}>收起</button></div>
        </div>
        {report.findings.map((item) => <details className="flat" key={item.rule_id}>
          <summary><b>{item.title}</b> · {item.summary_zh}</summary>
          <p>{item.detail_zh}</p>
          {item.suggested_actions.map((action) => <p key={action.label_zh}>{action.label_zh}</p>)}
          <pre className="codebox">{item.evidence.join("\n")}</pre>
        </details>)}
        {report.suspect_mods.map((mod) => <details className="flat" key={mod.file_name + mod.mod_id}>
          <summary><b>{mod.confidence_label} · {mod.mod_id}</b> · {mod.file_name} · 命中 {mod.hit_count} 帧</summary>
          <pre className="codebox">{mod.matched_frames.join("\n")}</pre>
        </details>)}
      </div>}
      {lines.length > 0 ? <VirtualLogPane buffer={visible} />
        : !history.loading && <p className="blank">{runId ? "这次启动没有对应类型的日志。" : "尚无运行记录，启动游戏后实时日志会出现在这里。"}</p>}
    </div>
    <div className="tail micro">
      <span>显示 {visible.lines.length} / 共 {lines.length} 行日志</span>
      <span>显示与导出时会自动隐藏账号令牌与本机路径</span>
    </div>
  </>;
}
