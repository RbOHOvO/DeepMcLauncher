/** 按发起窗口和安装流程路由取消请求，并管理取消按钮短暂的等待状态。 */
import { useEffect, useRef, useState } from "react";
import { cancelDmcCall, toDmcError, useWindowCallIds } from "@/api/dmc";
import type { TaskProgressItem } from "@/api/types";
import { cancelModpackImport, useModpackImportState } from "@/pages/downloads/importTracker";
import { cancelCoreInstall, useCoreInstallState } from "@/pages/downloads/installTracker";
import type { AppActions } from "@/state/types";
import { resolveTaskTitle } from "@/state/taskLabels";

export function useTaskCancellation(pushToast: AppActions["pushToast"]) {
  const ownCallIds = useWindowCallIds();
  const coreInstall = useCoreInstallState();
  const packImport = useModpackImportState();
  const [cancellingIds, setCancellingIds] = useState<Set<string>>(() => new Set());
  const timersRef = useRef(new Set<number>());
  // 旧请求可能在组件重新挂载后完成，只允许当前挂载周期更新按钮和提示。
  const generationRef = useRef(0);

  useEffect(() => {
    const generation = generationRef.current + 1;
    generationRef.current = generation;
    const timers = timersRef.current;
    return () => {
      generationRef.current = generation + 1;
      for (const id of timers) window.clearTimeout(id);
      timers.clear();
    };
  }, []);

  function requestCancel(callId: string) {
    if (coreInstall.active?.callId === callId) return cancelCoreInstall();
    if (packImport.active?.callId === callId) return cancelModpackImport();
    return cancelDmcCall(callId);
  }

  function canCancel(task: TaskProgressItem) {
    return task.status === "running" && Boolean(task.call_id && ownCallIds.has(task.call_id));
  }

  function scheduleButtonReset(taskId: string, generation: number) {
    const timer = window.setTimeout(() => {
      timersRef.current.delete(timer);
      if (generationRef.current !== generation) return;
      setCancellingIds((previous) => {
        const next = new Set(previous);
        next.delete(taskId);
        return next;
      });
    }, 600);
    timersRef.current.add(timer);
  }

  async function cancelTask(task: TaskProgressItem) {
    const callId = task.call_id;
    if (!callId || !ownCallIds.has(callId)) return;
    const generation = generationRef.current;
    setCancellingIds((prev) => new Set(prev).add(task.task_id));
    try {
      const hit = await requestCancel(callId);
      if (generationRef.current !== generation) return;
      const name = resolveTaskTitle(task);
      pushToast({
        tone: "info",
        message: hit ? `已请求取消「${name}」` : `「${name}」已完成或无法取消`,
      });
    } catch (failure) {
      if (generationRef.current !== generation) return;
      pushToast({ tone: "error", message: "取消任务失败", error: toDmcError(failure) });
    } finally {
      if (generationRef.current === generation) scheduleButtonReset(task.task_id, generation);
    }
  }

  return { canCancel, cancelTask, cancellingIds };
}
