/** 下载工作区共用的项目图标、简约旋环等待、数量格式化与任务进度条。 */
import { memo, useState } from "react";
import { PROJECT_FALLBACK_ICON } from "@/assets/icons";
import type { TaskProgressItem } from "@/api/types";
import { formatBytes, formatSpeed } from "@/utils/format";

export { formatBytes };

export type ProjectIconTone = "ink" | "muted" | "sig";

/* [POLISH:P2-6] 构成主义字块占位图标：Barlow 800 首字母 + 右上 45° 分类色阶切角 */
function monogramChar(title?: string): string {
  const match = title?.trim().match(/[A-Za-z0-9\u4e00-\u9fff]/);
  return match ? match[0].toUpperCase() : "M";
}

export const ProjectIcon = memo(function ProjectIcon({
  url,
  title,
  tone = "ink",
  large = false,
}: {
  url?: string | null;
  title?: string;
  tone?: ProjectIconTone;
  large?: boolean;
}) {
  const [failed, setFailed] = useState<string>();
  const className = large ? "proj-icon-lg" : "proj-icon";
  if (url?.startsWith("https://") && url !== failed) {
    return <img className={className} src={url} alt="" loading="eager" decoding="async" onError={() => setFailed(url)} />;
  }
  if (!title) {
    return <span className={className} aria-hidden="true" dangerouslySetInnerHTML={{ __html: PROJECT_FALLBACK_ICON }} />;
  }
  const ch = monogramChar(title);
  const cornerFill = tone === "sig" ? "var(--sig)" : tone === "muted" ? "var(--ink-muted)" : "var(--ink)";
  const isCjk = /[\u4e00-\u9fff]/.test(ch);
  return <span className={`${className} proj-monogram`} aria-hidden="true">
    <svg viewBox="0 0 40 40" xmlns="http://www.w3.org/2000/svg">
      <rect x="0.75" y="0.75" width="38.5" height="38.5" fill="var(--surface-2)" stroke="var(--rule-strong)" strokeWidth="1.5" />
      <path d="M27 0H40V13Z" fill={cornerFill} />
      <text x="19" y="21.5" textAnchor="middle" dominantBaseline="central"
        fill="var(--ink)"
        fontFamily={isCjk ? '"PingFang SC","Microsoft YaHei",sans-serif' : '"Barlow Condensed","IBM Plex Sans",sans-serif'}
        fontWeight="800" fontSize={isCjk ? "19" : "24"}>{ch}</text>
    </svg>
  </span>;
});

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

const taskLabels: Record<string, string> = {
  "mc.install_instance": "游戏核心安装", "mc.change_loader": "变更加载器", "mc.verify_instance": "核验修复核心",
  "mod.install": "模组安装", "content.install": "资源安装", "mod.batch_update": "批量更新模组",
  "batch_mod_update": "批量更新模组", "mod.install_missing_deps": "补齐缺失前置",
  "install_missing_deps": "补齐缺失前置", "instance.import": "整合包导入",
  "instance.import_external_mc": "导入外部版本", "instance.export": "整合包导出",
  "java.install": "Java 运行时安装", "mc.launch": "启动准备",
};
const statuses: Record<string, string> = {
  running: "进行中", PAUSED_NO_MIRROR: "下载源已暂停", paused: "已暂停", pending: "等待中", queued: "排队中",
};

function resolveStripLabel(task: TaskProgressItem): string {
  const direct = taskLabels[task.label] ?? taskLabels[task.task_id];
  if (direct) return direct;
  for (const [key, title] of Object.entries(taskLabels)) {
    if (task.task_id.startsWith(`${key}_`) || task.task_id.startsWith(`${key}:`) || task.label.startsWith(`${key}_`)) {
      return title;
    }
  }
  return task.label;
}

export const TaskStrip = memo(function TaskStrip({ task, onCancel, cancelling = false }: {
  task: TaskProgressItem; onCancel?: (task: TaskProgressItem) => void; cancelling?: boolean;
}) {
  const ratio = task.total_bytes > 0 ? task.completed_bytes / task.total_bytes
    : task.total_files > 0 ? task.completed_files / task.total_files : undefined;
  const label = resolveStripLabel(task);
  return <div className="dl-task">
    <div className="bar"><b>{label}</b><span className="dl-task-meta">
      <span className="micro">{statuses[task.status] ?? task.status}</span>
      {onCancel && task.status === "running" && <button type="button" className="btn danger dl-task-cancel"
        disabled={cancelling} onClick={() => onCancel(task)}>{cancelling ? "正在取消…" : "取消"}</button>}
    </span></div>
    <progress aria-label={label} max={1} value={ratio === undefined ? undefined : Math.min(ratio, 1)} />
    <div className="micro">{formatBytes(task.completed_bytes)} / {task.total_bytes ? formatBytes(task.total_bytes) : "待统计"} · {formatSpeed(task.speed_bytes_per_sec, "0 KB/s")} · {task.completed_files}/{task.total_files} 文件</div>
  </div>;
});
