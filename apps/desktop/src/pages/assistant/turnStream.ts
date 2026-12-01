/** 批量发布会话增量，协调消息发送、日记重载与后台轮次收尾。 */
import { dmcCall, toDmcError } from "@/api/dmc";
import type { AiStreamDeltaEvent, DmcError } from "@/api/types";
import {
  aiSessionOpenKey, aiSessionsKey, invalidatePrefix, setCached,
} from "@/state/dataCache";
import type { ComposerSubmission } from "./composerDrafts";
import { clearQueue, nextTurnAfterSettlement, type TurnPreset } from "./turnQueue";
import { refreshMutatedVersions } from "./turnMutations";
import { openSession } from "./sessionActions";
import {
  sessionKey, type HarnessMode, type PendingImage, type ReasoningEffort, type SessionOpen,
  type SessionScope, type TurnOutcome,
} from "./sessionTypes";

export function sameSessionScope(a: SessionScope, b: SessionScope): boolean {
  return a.kind === b.kind && (a.kind === "global" || (b.kind === "instance" && a.instance_id === b.instance_id));
}

export interface TurnHooks {
  onMutated?: () => void;
  onFinished?: () => void;
}

export interface TurnOptions {
  preset?: TurnPreset;
  attachedRunId?: string;
  repairMode?: boolean;
  submission?: ComposerSubmission;
}

export interface TurnJob {
  id: number;
  base: SessionOpen;
  submission?: ComposerSubmission;
  input: string;
  inputImages?: { name: string; dataUrl: string }[];
  events: AiStreamDeltaEvent[];
  running: boolean;
  settled?: SessionOpen;
  outcome?: TurnOutcome;
  error?: DmcError;
}

const STREAM_BATCH_MS = 40;
let nextJobId = 0;
const jobs = new Map<string, TurnJob>();
const subscribers = new Map<string, Set<() => void>>();
const runningListeners = new Set<() => void>();
let runningSnapshot: ReadonlySet<string> = new Set();

function notifyTurn(key: string) {
  subscribers.get(key)?.forEach((listener) => listener());
}

export function subscribeRunningKeys(listener: () => void) {
  runningListeners.add(listener);
  return () => { runningListeners.delete(listener); };
}

export function getRunningKeysSnapshot(): ReadonlySet<string> {
  return runningSnapshot;
}

export function subscribeTurn(key: string, listener: () => void) {
  const group = subscribers.get(key) ?? new Set<() => void>();
  group.add(listener);
  subscribers.set(key, group);
  return () => {
    group.delete(listener);
    if (!group.size) subscribers.delete(key);
  };
}

function publish(key: string, job: TurnJob) {
  jobs.set(key, job);
  if (job.running !== runningSnapshot.has(key)) {
    const next = new Set(runningSnapshot);
    if (job.running) next.add(key);
    else next.delete(key);
    runningSnapshot = next;
    runningListeners.forEach((listener) => listener());
  }
  notifyTurn(key);
}

export function streamFor(key: string) { return jobs.get(key); }

export function liveInputFor(key: string): string | undefined {
  const raw = jobs.get(key)?.input?.trim();
  return raw || undefined;
}

/** 清除已落盘的非运行态任务，避免 `/compact` 或 `undo` 后切回会话读取过期 `settled`。 */
export function clearSettledJob(key: string) {
  const current = jobs.get(key);
  if (!current || current.running) return;
  jobs.delete(key);
  notifyTurn(key);
}

/** 后台复核更新会话后同步更新非运行态 `settled` 引用（保持原 `job.id` 避免重复触发收尾）。 */
export function syncSettledSession(key: string, updated: SessionOpen) {
  const current = jobs.get(key);
  if (!current || current.running) return;
  jobs.set(key, { ...current, settled: updated });
  notifyTurn(key);
}

/** 删除会话时一并清理残留的非运行态任务与消息队列。 */
export function clearTurnState(key: string) {
  clearSettledJob(key);
  clearQueue(key);
}

export function startTurn(
  base: SessionOpen,
  input: string,
  profile_id: string,
  mode: HarnessMode,
  effort: ReasoningEffort,
  subscribeToAi: (listener: (event: AiStreamDeltaEvent) => void) => () => void,
  expectedScope?: SessionScope,
  hooks?: TurnHooks,
  images?: PendingImage[],
  { attachedRunId, repairMode, preset, submission }: TurnOptions = {},
) {
  if (expectedScope && !sameSessionScope(base.scope, expectedScope)) return;
  const { scope, session_id } = base;
  const key = sessionKey(scope, session_id);
  if (jobs.get(key)?.running) return;
  const imagePreviews = images?.length
    ? images.map((img) => ({ name: img.file_name ?? "图片", dataUrl: img.data_url }))
    : undefined;
  const imagePayload = images?.length
    ? images.map(({ mime_type, data_base64, file_name, width, height }) => ({
      mime_type,
      data_base64,
      ...(file_name ? { file_name } : {}),
      ...(width ? { width } : {}),
      ...(height ? { height } : {}),
    }))
    : undefined;
  const displayInput = input.trim() || (images?.length ? "请查看附带的图片并结合当前上下文分析。" : "");
  const job: TurnJob = {
    id: ++nextJobId,
    base,
    submission,
    input: displayInput,
    inputImages: imagePreviews,
    events: [],
    running: true,
  };
  let timer: ReturnType<typeof setTimeout> | undefined;
  let listRefreshedOnStart = false;
  const pending: AiStreamDeltaEvent[] = [];

  // 相邻文本只发布一次。收尾前同步刷出尾批，防止日记重载吞掉最后几个字。
  function flush() {
    if (timer !== undefined) clearTimeout(timer);
    timer = undefined;
    if (!pending.length) return;
    for (let i = 0; i < pending.length; i++) {
      const event = pending[i];
      if (event.kind !== "text" && event.kind !== "reasoning") {
        job.events.push(event);
        continue;
      }
      let delta = event.delta;
      while (i + 1 < pending.length) {
        const next = pending[i + 1];
        if (next.kind !== event.kind || next.turn_id !== event.turn_id) break;
        delta += next.delta;
        i++;
      }
      const previous = job.events.at(-1);
      if (previous?.kind === event.kind && previous.turn_id === event.turn_id) {
        job.events[job.events.length - 1] = { ...event, delta: previous.delta + delta };
      } else {
        job.events.push({ ...event, delta });
      }
    }
    pending.length = 0;
    publish(key, { ...job, events: [...job.events] });
  }

  const stopListening = subscribeToAi((event) => {
    if (event.session_id !== session_id) return;
    if (!listRefreshedOnStart) {
      listRefreshedOnStart = true;
      invalidatePrefix(aiSessionsKey(scope));
    }
    pending.push(event);
    timer ??= setTimeout(flush, STREAM_BATCH_MS);
  });

  publish(key, { ...job, events: [] });
  void (async () => {
    try {
      job.outcome = await dmcCall<TurnOutcome>("ai.send_message", {
        scope,
        session_id,
        text: preset?.text ?? input,
        ...(preset ? { preset_id: preset.presetId } : {}),
        ...(imagePayload ? { images: imagePayload } : {}),
        ...(attachedRunId ? { attached_run_id: attachedRunId } : {}),
        ...(repairMode ? { repair_mode: true } : {}),
        profile_id,
        mode,
        effort,
      });
      submission?.accept();
    } catch (failure) {
      job.error = toDmcError(failure);
    }
    flush();
    try {
      job.settled = await openSession(scope, session_id);
      setCached(aiSessionOpenKey(scope, session_id), job.settled);
    } catch (failure) {
      job.error ??= toDmcError(failure);
    } finally {
      stopListening();
      flush();
      job.running = false;

      if (refreshMutatedVersions(job)) hooks?.onMutated?.();
      hooks?.onFinished?.();

      invalidatePrefix(aiSessionsKey(scope));
      const settledJob: TurnJob = {
        ...job,
        submission: undefined,
        input: job.settled ? "" : job.input,
        events: job.settled ? [] : [...job.events],
      };
      publish(key, settledJob);

      const completedCleanly = !job.error && job.outcome?.status.kind === "completed";
      const next = nextTurnAfterSettlement(key, completedCleanly);
      if (next) {
        const target = job.settled ?? base;
        startTurn(
          target, next.text, next.profileId, next.mode, next.effort,
          subscribeToAi, next.expectedScope ?? target.scope, hooks, next.images, { preset: next.preset, submission: next.submission },
        );
      }

      setTimeout(() => {
        const current = jobs.get(key);
        if (current && current.id === settledJob.id && !current.running) jobs.delete(key);
      }, 60_000);
    }
  })();
}
