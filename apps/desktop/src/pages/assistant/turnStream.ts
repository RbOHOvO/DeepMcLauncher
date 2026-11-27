/** 在全局状态旁路订阅增量，保留换页期间的执行与结账状态。 */
import { dmcCall, toDmcError } from "@/api/dmc";
import type { AiStreamDeltaEvent, DmcError } from "@/api/types";
import { openSession } from "./sessionActions";
import { sessionKey, type SessionOpen, type TurnOutcome } from "./sessionTypes";

interface TurnJob {
  base: SessionOpen;
  input: string;
  events: AiStreamDeltaEvent[];
  running: boolean;
  settled?: SessionOpen;
  outcome?: TurnOutcome;
  error?: DmcError;
}
const jobs = new Map<string, TurnJob>();
const subscribers = new Map<string, Set<() => void>>();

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
  subscribers.get(key)?.forEach((listener) => listener());
}

export function streamFor(key: string) { return jobs.get(key); }

export function startTurn(base: SessionOpen, input: string, profile_id: string,
  subscribeToAi: (listener: (event: AiStreamDeltaEvent) => void) => () => void) {
  const { scope, session_id } = base;
  const key = sessionKey(scope, session_id);
  if (jobs.get(key)?.running) return;
  const job: TurnJob = { base, input, events: [], running: true };
  let frame = 0;

  const stopListening = subscribeToAi((event) => {
    if (event.session_id !== session_id) return;
    const previous = job.events.at(-1);
    if ((event.kind === "text" || event.kind === "reasoning") && previous?.kind === event.kind
      && previous.turn_id === event.turn_id) {
      job.events[job.events.length - 1] = { ...event, delta: previous.delta + event.delta };
    } else {
      job.events.push(event);
    }
    if (!frame) frame = requestAnimationFrame(() => {
      frame = 0;
      publish(key, { ...job, events: [...job.events] });
    });
  });

  publish(key, { ...job, events: [] });
  void (async () => {
    try {
      job.outcome = await dmcCall<TurnOutcome>("ai.send_message", { scope, session_id, text: input, profile_id });
    } catch (failure) {
      job.error = toDmcError(failure);
    }
    try {
      job.settled = await openSession(scope, session_id);
    } catch (failure) {
      job.error ??= toDmcError(failure);
    } finally {
      stopListening();
      cancelAnimationFrame(frame);
      job.running = false;
      publish(key, { ...job, input: job.settled ? "" : job.input, events: job.settled ? [] : [...job.events] });
      const completed = jobs.get(key);
      setTimeout(() => { if (jobs.get(key) === completed) jobs.delete(key); }, 60_000);
    }
  })();
}
