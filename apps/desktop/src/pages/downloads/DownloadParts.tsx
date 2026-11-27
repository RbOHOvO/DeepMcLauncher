/** 下载工作区共用的项目图标、简约旋环等待、数量格式化与任务进度条。 */
import { useState } from "react";
import { PROJECT_FALLBACK_ICON } from "@/assets/icons";
import type { TaskProgressItem } from "@/api/types";

export function ProjectIcon({ url, large = false }: { url?: string | null; large?: boolean }) {
  const [failed, setFailed] = useState<string>();
  const className = large ? "proj-icon-lg" : "proj-icon";
  return url?.startsWith("https://") && url !== failed
    ? <img className={className} src={url} alt="" loading="eager" decoding="async" onError={() => setFailed(url)} />
    : <span className={className} aria-hidden="true" dangerouslySetInnerHTML={{ __html: PROJECT_FALLBACK_ICON }} />;
}

export function LoadingState({ title, detail }: { title: string; detail?: string }) {
  return <div className="dl-loading" role="status" aria-live="polite">
    <svg className="dl-ring" viewBox="0 0 28 28" aria-hidden="true">
      <circle className="dl-ring-track" cx="14" cy="14" r="10.5" />
      <circle className="dl-ring-arc" cx="14" cy="14" r="10.5" />
    </svg>
    <b>{title}</b>
    {detail && <span className="micro">{detail}</span>}
  </div>;
}

export function InlineSpinner({ label }: { label: string }) {
  return <span className="dl-inline-spin micro" role="status" aria-live="polite">
    <svg className="dl-ring sm" viewBox="0 0 20 20" aria-hidden="true">
      <circle className="dl-ring-track" cx="10" cy="10" r="7.5" />
      <circle className="dl-ring-arc" cx="10" cy="10" r="7.5" />
    </svg>
    <span>{label}</span>
  </span>;
}

export function formatDownloads(count: number): string {
  if (count >= 1e8) return `${(count / 1e8).toFixed(2)} 亿次下载`;
  if (count >= 1e4) return `${(count / 1e4).toFixed(1)} 万次下载`;
  return `${count.toLocaleString()} 次下载`;
}

export function QueryError({ message, retry }: { message?: string; retry: () => void }) {
  if (!message) return null;
  return <div className="notice bad" role="alert"><span>{message}</span>
    <button className="btn" onClick={retry}>重试</button></div>;
}

function bytes(n: number): string {
  if (n < 1000) return `${n} B`;
  if (n < 1e6) return `${(n / 1000).toFixed(1)} KB`;
  return `${(n / 1e6).toFixed(1)} MB`;
}

const taskLabels: Record<string, string> = {
  "mc.install_instance": "游戏核心安装", "mod.install": "模组安装", "mc.launch": "启动准备",
};
const statuses: Record<string, string> = {
  running: "进行中", PAUSED_NO_MIRROR: "下载源已暂停", paused: "已暂停", pending: "等待中", queued: "排队中",
};

export function TaskStrip({ task, onCancel, cancelling = false }: {
  task: TaskProgressItem; onCancel?: () => void; cancelling?: boolean;
}) {
  const ratio = task.total_bytes > 0 ? task.completed_bytes / task.total_bytes
    : task.total_files > 0 ? task.completed_files / task.total_files : undefined;
  const label = taskLabels[task.label] ?? taskLabels[task.task_id] ?? task.label;
  return <div className="dl-task">
    <div className="bar"><b>{label}</b><span className="dl-task-meta">
      <span className="micro">{statuses[task.status] ?? task.status}</span>
      {onCancel && task.status === "running" && <button type="button" className="btn danger dl-task-cancel"
        disabled={cancelling} onClick={onCancel}>{cancelling ? "正在取消…" : "取消"}</button>}
    </span></div>
    <progress aria-label={label} max={1} value={ratio === undefined ? undefined : Math.min(ratio, 1)} />
    <div className="micro">{bytes(task.completed_bytes)} / {task.total_bytes ? bytes(task.total_bytes) : "待统计"} · {(task.speed_bytes_per_sec / 1e6).toFixed(2)} MB/s · {task.completed_files}/{task.total_files} 文件</div>
  </div>;
}
