//! Subscribe only the log viewport and its counters to live batches for the selected run.
import { useMemo, type ReactNode } from "react";
import { VirtualLogPane } from "@/components/VirtualLogPane";
import { appendLogLines, EMPTY_LOG, mergeLogHistory, selectLogView, type LogLevel } from "@/state/logWindow";
import { useRunLogBuffer } from "@/state/store";
import { FileStatus } from "./FileStatus";

interface OutputProps {
  active: boolean;
  runId: string;
  live: boolean;
  level: LogLevel;
  history: { data?: { lines: string[] }; loading: boolean; fetching: boolean; error: string };
  busy: string;
  error?: string;
  children: ReactNode;
}

export function RunLogOutput({ active, runId, live, level, history, busy, error, children }: OutputProps) {
  const buffer = useRunLogBuffer(runId, active);
  const historyLines = history.data?.lines;
  const saved = useMemo(() => historyLines ? appendLogLines(EMPTY_LOG, historyLines) : EMPTY_LOG, [historyLines]);
  const tail = buffer?.lines ?? EMPTY_LOG;
  const useTail = live || history.fetching || Boolean(history.error) || !saved.length;
  const lines = useMemo(() => useTail ? mergeLogHistory(saved, tail) : saved, [saved, tail, useTail]);
  const view = useMemo(() => selectLogView(lines, level), [lines, level]);

  return <>
    <FileStatus busy={busy || (history.loading && !buffer ? "正在读取日志…" : "")}
      error={error || (!live || !buffer ? history.error : "")} />
    <div className="scroll fillcol">
      {children}
      {lines.length > 0 ? <VirtualLogPane view={view} key={runId} />
        : !history.loading && <p className="blank">{runId ? "这次启动没有对应类型的日志。" : "尚无运行记录，启动游戏后实时日志会出现在这里。"}</p>}
    </div>
    <div className="tail micro">
      <span>显示 {view.length} / 共 {lines.length} 行日志</span>
      <span>显示与导出时会自动隐藏账号令牌与本机路径</span>
    </div>
  </>;
}
