/** 展示单个任务的进度与速率，并按已知总字节数汇总任务中心的进度环。 */
import type { TaskProgressItem } from "@/api/types";
import { resolveTaskTitle } from "@/state/taskLabels";
import { formatBytes, formatSpeed } from "@/utils/format";

function ratioOf(task: TaskProgressItem): number | undefined {
  if (task.total_bytes > 0) return Math.min(1, task.completed_bytes / task.total_bytes);
  if (task.total_files > 0) return Math.min(1, task.completed_files / task.total_files);
  return undefined;
}

export function aggregateTaskProgress(tasks: TaskProgressItem[]): number | undefined {
  if (!tasks.length) return undefined;
  let totalBytes = 0;
  let doneBytes = 0;
  for (const item of tasks) {
    if (item.total_bytes > 0) {
      totalBytes += item.total_bytes;
      doneBytes += Math.min(item.completed_bytes, item.total_bytes);
    }
  }
  if (totalBytes > 0) return Math.min(1, doneBytes / totalBytes);
  const ratios = tasks.map(ratioOf).filter((v): v is number => v !== undefined);
  return ratios.length ? ratios.reduce((a, b) => a + b, 0) / ratios.length : undefined;
}

interface TaskProgressRowProps {
  task: TaskProgressItem;
  instanceName?: string;
  canCancel: boolean;
  cancelling: boolean;
  onCancel: (task: TaskProgressItem) => Promise<void>;
  onOpenInstance: (instanceId: string) => void;
}

export function TaskProgressRow({
  task, instanceName, canCancel, cancelling, onCancel, onOpenInstance,
}: TaskProgressRowProps) {
  const title = resolveTaskTitle(task);
  const instanceId = task.instance_id;
  const ratio = ratioOf(task);
  const percent = ratio === undefined ? undefined : Math.round(ratio * 100);
  const itemSpeed = formatSpeed(task.speed_bytes_per_sec);
  return (
    <article className="tc-task">
      <div className="tc-task-top">
        <div className="tc-task-title">
          <b>{title}</b>
          {instanceName && instanceId && (
            <button type="button" className="tc-inst" onClick={() => onOpenInstance(instanceId)}>
              {instanceName}
            </button>
          )}
        </div>
        <div className="tc-task-right">
          <span className="tc-pct mono">{percent === undefined ? "…" : `${percent}%`}</span>
          {canCancel && (
            <button
              type="button"
              className="tc-stop"
              disabled={cancelling}
              aria-label={`取消 ${title}`}
              title={cancelling ? "正在取消…" : "取消任务"}
              onClick={() => void onCancel(task)}
            >
              <svg viewBox="0 0 16 16" fill="none" stroke="currentColor" strokeWidth="1.5" aria-hidden="true">
                <path d="M4.5 4.5 11.5 11.5M11.5 4.5 4.5 11.5" />
              </svg>
            </button>
          )}
        </div>
      </div>
      <div
        className="tc-rail"
        role="progressbar"
        aria-label={title}
        aria-valuenow={percent}
        aria-valuemin={0}
        aria-valuemax={100}
      >
        <div
          className={`tc-fill${percent === undefined ? " indet" : ""}`}
          style={percent === undefined ? undefined : { width: `${percent}%` }}
        />
      </div>
      <div className="tc-telemetry mono">
        <span>
          {formatBytes(task.completed_bytes)}
          {task.total_bytes > 0 ? ` / ${formatBytes(task.total_bytes)}` : ""}
          {task.total_files > 0 ? ` · ${task.completed_files}/${task.total_files} 文件` : ""}
        </span>
        <span className={itemSpeed ? "tc-spd" : undefined}>{itemSpeed || "处理中"}</span>
      </div>
    </article>
  );
}
