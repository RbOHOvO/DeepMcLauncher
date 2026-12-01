/** 在窗口工具栏汇总任务进度，展开后展示进行中的任务和最近记录。 */
import { useEffect, useMemo, useRef } from "react";
import { useAppActions, useAppSelector, useLiveTasks } from "@/state/store";
import { resolveTaskTitle } from "@/state/taskLabels";
import { formatRelativeTime, formatSpeed } from "@/utils/format";
import { aggregateTaskProgress, TaskProgressRow } from "./TaskProgressRow";
import { useTaskCancellation } from "./useTaskCancellation";
import "./task-center.css";

const RING_R = 11.5;
const RING_C = 2 * Math.PI * RING_R;

const HISTORY_MARKS = new Map([
  ["completed", { label: "已完成", tone: "ok", path: "M3.2 8.4 6.5 11.6 12.8 4.8" }],
  ["cancelled", { label: "已取消", tone: "warn", path: "M4.5 4.5 11.5 11.5M11.5 4.5 4.5 11.5" }],
  ["PAUSED_NO_MIRROR", { label: "下载源已暂停", tone: "warn", path: "M5.5 4.2v7.6M10.5 4.2v7.6" }],
]);
const FAILURE_MARK = { label: "失败", tone: "bad", path: "M8 3.5v5.6M8 11.7v1" };

function HistoryMark({ status }: { status: string }) {
  const { label, tone, path } = HISTORY_MARKS.get(status) ?? FAILURE_MARK;
  return (
    <svg className={`tc-hmark ${tone}`} viewBox="0 0 16 16" fill="none" stroke="currentColor"
      strokeWidth={status === "cancelled" ? "1.6" : "1.7"} aria-label={label}>
      <path d={path} />
    </svg>
  );
}

export function TaskCenter({
  open, onToggle, onClose,
}: {
  open: boolean;
  onToggle: () => void;
  onClose: () => void;
}) {
  const downloadsActive = useAppSelector((s) => s.page === "downloads");
  const instances = useAppSelector((s) => s.instances);
  const { navigate, setSelectedInstanceId, clearTaskHistory, pushToast } = useAppActions();
  const { tasks, taskHistory } = useLiveTasks();
  const { canCancel, cancelTask, cancellingIds } = useTaskCancellation(pushToast);
  const btnRef = useRef<HTMLButtonElement>(null);
  const popRef = useRef<HTMLElement>(null);

  const activeTasks = [...tasks.values()];
  const busy = activeTasks.length > 0;
  const totalSpeed = activeTasks.reduce((sum, item) => sum + (item.speed_bytes_per_sec || 0), 0);
  const overall = aggregateTaskProgress(activeTasks);
  const speedText = formatSpeed(totalSpeed);
  const instanceNames = useMemo(
    () => new Map(instances.map((inst) => [inst.id, inst.name])),
    [instances],
  );
  const instanceNameById = (id?: string) => (id ? instanceNames.get(id) : undefined);

  useEffect(() => {
    if (!open) return;
    const onPointer = (event: PointerEvent) => {
      if (event.target instanceof Node
        && !popRef.current?.contains(event.target)
        && !btnRef.current?.contains(event.target)) {
        onClose();
      }
    };
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape" && !event.defaultPrevented) {
        event.preventDefault();
        onClose();
        btnRef.current?.focus();
      }
    };
    document.addEventListener("pointerdown", onPointer);
    document.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("pointerdown", onPointer);
      document.removeEventListener("keydown", onKey);
    };
  }, [open, onClose]);

  function jumpToInstance(instanceId: string) {
    setSelectedInstanceId(instanceId);
    onClose();
    navigate("versions");
  }

  const ringOffset = overall === undefined ? RING_C * 0.68 : RING_C * (1 - Math.max(0.06, overall));

  return <>
    <button
      type="button"
      ref={btnRef}
      className={`win-btn tc-trigger${busy ? " is-busy" : ""}${open ? " is-open" : ""}`}
      aria-label="下载与任务中心"
      aria-haspopup="dialog"
      aria-expanded={open}
      title={busy
        ? `任务中心：${activeTasks.length} 项进行中${speedText ? ` · ${speedText}` : ""}`
        : "任务中心"}
      onClick={onToggle}
    >
      <svg className="tc-ico" viewBox="0 0 29 29" fill="none" stroke="currentColor" strokeLinecap="butt" aria-hidden="true">
        {busy ? (
          <>
            <circle className="tc-ring-bg" cx="14.5" cy="14.5" r={RING_R} strokeWidth="1.5" />
            <circle
              className={`tc-ring-fg${overall === undefined ? " indet" : ""}`}
              cx="14.5" cy="14.5" r={RING_R} strokeWidth="1.7"
              strokeDasharray={RING_C} strokeDashoffset={ringOffset}
            />
            <g className="tc-arrow">
              <path d="M14.5 9.2v8.8M10.9 14.7 14.5 18.3l3.6-3.6" strokeWidth="1.45" />
            </g>
          </>
        ) : (
          <>
            <g className="tc-arrow">
              <path d="M14.5 5.2v12.2M9.6 12.6 14.5 17.5l4.9-4.9" strokeWidth="1.4" />
            </g>
            <path d="M6.8 19.6v2.7h15.4v-2.7" strokeWidth="1.4" />
          </>
        )}
      </svg>
      {busy && activeTasks.length > 1 && <span className="tc-count mono">{activeTasks.length}</span>}
    </button>

    {open && <section ref={popRef} className="tc-pop" role="dialog" aria-label="下载与任务中心">
      <header className="tc-head">
        <div className="tc-head-left">
          <strong>任务中心</strong>
          {busy ? (
            <span className="tc-live mono">
              <i className="tc-dot" aria-hidden="true" />
              {activeTasks.length} 项进行中{speedText ? ` · ${speedText}` : ""}
            </span>
          ) : (
            <span className="tc-idle mono">空闲</span>
          )}
        </div>
        <button type="button" className="tc-close" aria-label="关闭任务中心" onClick={onClose}>
          <svg viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="1.5" aria-hidden="true">
            <path d="M5 5 15 15M15 5 5 15" />
          </svg>
        </button>
      </header>

      <div className="tc-body scroll">
        {busy ? (
          <div className="tc-active-list">
            {activeTasks.map((task) => (
              <TaskProgressRow key={task.task_id} task={task} instanceName={instanceNameById(task.instance_id)}
                cancelling={cancellingIds.has(task.task_id)} canCancel={canCancel(task)}
                onCancel={cancelTask} onOpenInstance={jumpToInstance} />
            ))}
          </div>
        ) : (
          <div className="tc-empty">
            <svg className="tc-empty-glyph" viewBox="0 0 40 40" fill="none" aria-hidden="true">
              <rect x="6.5" y="6.5" width="27" height="27" rx="3" stroke="currentColor" strokeWidth="1.25" opacity="0.32" />
              <path d="M20 12.5v11.2M15.8 19.6 20 23.8l4.2-4.2" stroke="currentColor" strokeWidth="1.4" />
              <path d="M13.5 27.5h13" stroke="currentColor" strokeWidth="1.35" opacity="0.6" />
              <rect x="30.5" y="6.5" width="3" height="3" fill="var(--sig)" />
            </svg>
            <p className="tc-empty-title">暂无进行中的任务</p>
            <p className="tc-empty-sub">下载核心、变更加载器或导出整合包时，进度会实时同步于此</p>
          </div>
        )}

        {taskHistory.length > 0 && (
          <div className="tc-hist">
            <div className="tc-hist-head">
              <span className="mono">最近记录 · {taskHistory.length}</span>
              <button type="button" className="tc-clear" onClick={clearTaskHistory}>清空记录</button>
            </div>
            <div className="tc-hist-list">
              {taskHistory.map((item) => {
                const title = resolveTaskTitle(item);
                const instanceId = item.instance_id;
                const instName = instanceNameById(instanceId);
                return (
                  <div key={`${item.task_id}:${item.finished_at}`} className="tc-hist-row">
                    <HistoryMark status={item.status} />
                    <div className="tc-hist-main">
                      <b>{title}</b>
                      {instName && instanceId && (
                        <button type="button" className="tc-inst subtle" onClick={() => jumpToInstance(instanceId)}>
                          {instName}
                        </button>
                      )}
                    </div>
                    <span className="tc-hist-meta mono">
                      {item.total_files > 0 ? `${item.completed_files}/${item.total_files} · ` : ""}
                      {formatRelativeTime(item.finished_at)}
                    </span>
                  </div>
                );
              })}
            </div>
          </div>
        )}
      </div>

      <footer className="tc-foot">
        <button
          type="button"
          className="tc-foot-btn"
          onClick={() => {
            onClose();
            navigate(downloadsActive ? "versions" : "downloads");
          }}
        >
          <span className="tc-foot-copy">
            <b>{downloadsActive ? "前往版本库" : "前往下载中心"}</b>
            <small>{downloadsActive ? "管理已装版本与加载器" : "游戏核心 · 模组资源 · 整合包"}</small>
          </span>
          <svg className="tc-foot-arr" viewBox="0 0 18 18" fill="none" stroke="currentColor" strokeWidth="1.5" aria-hidden="true">
            <path d="M3.5 9h10.5M9.8 4.8 14 9l-4.2 4.2" />
          </svg>
        </button>
      </footer>
    </section>}
  </>;
}
