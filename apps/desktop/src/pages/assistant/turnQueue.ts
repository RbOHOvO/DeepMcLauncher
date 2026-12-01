/** 按会话保存待发送消息。订阅与队列快照独立于流式文本更新。 */
import type { ComposerSubmission } from "./composerDrafts";
import type { HarnessMode, PendingImage, ReasoningEffort, SessionScope } from "./sessionTypes";

export interface TurnPreset { presetId: string; text: string }

interface QueuedTurn {
  preset?: TurnPreset;
  submission?: ComposerSubmission;
  text: string;
  images?: PendingImage[];
  profileId: string;
  mode: HarnessMode;
  effort: ReasoningEffort;
  expectedScope?: SessionScope;
}

interface QueuedTurnState {
  readonly items: readonly QueuedTurn[];
  readonly paused: boolean;
}

const EMPTY_QUEUE: QueuedTurnState = { items: [], paused: false };
const queues = new Map<string, QueuedTurnState>();
const queueSubscribers = new Map<string, Set<() => void>>();

function notifyQueue(key: string) {
  queueSubscribers.get(key)?.forEach((listener) => listener());
}

function setQueueState(key: string, next: QueuedTurnState) {
  if (next.items.length === 0) queues.delete(key);
  else queues.set(key, next);
  notifyQueue(key);
}

export function subscribeQueue(key: string, listener: () => void) {
  const group = queueSubscribers.get(key) ?? new Set<() => void>();
  group.add(listener);
  queueSubscribers.set(key, group);
  return () => {
    group.delete(listener);
    if (!group.size) queueSubscribers.delete(key);
  };
}

export function queueFor(key: string): QueuedTurnState {
  return queues.get(key) ?? EMPTY_QUEUE;
}

export function enqueueTurn(key: string, item: QueuedTurn) {
  const prev = queues.get(key) ?? EMPTY_QUEUE;
  setQueueState(key, { items: [...prev.items, item], paused: prev.paused });
}

export function clearQueue(key: string) {
  if (!queues.has(key)) return;
  queues.delete(key);
  notifyQueue(key);
}

export function shiftQueuedTurn(key: string, options?: { unpause?: boolean }): QueuedTurn | undefined {
  const prev = queues.get(key);
  if (!prev || prev.items.length === 0) return undefined;
  const [first, ...rest] = prev.items;
  const paused = options?.unpause ? false : prev.paused;
  setQueueState(key, { items: rest, paused });
  return first;
}

export function nextTurnAfterSettlement(key: string, completed: boolean): QueuedTurn | undefined {
  const queue = queues.get(key);
  if (!queue || queue.paused) return;
  // 中断后保留队首，等用户显式恢复，避免重复派发工具操作。
  if (completed) return shiftQueuedTurn(key);
  setQueueState(key, { ...queue, paused: true });
}
