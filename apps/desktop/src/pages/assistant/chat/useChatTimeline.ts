/** 合并会话日记、实时轮次和交互卡片，并单独缓存已完成轮次的统计。 */
import { useMemo } from "react";
import type { AiProfileSafeView, DesktopAiFeedbackEvent } from "@/api/types";
import { useAppSelector } from "@/state/store";
import { computeTelemetry, historyTimeline, liveTurn, type ChatTurn } from "../chatRecords";
import type { SessionOpen } from "../sessionTypes";
import type { TurnJob } from "../turnStream";

export function useChatTimeline(session: SessionOpen, job: TurnJob | undefined, activeProfile?: AiProfileSafeView) {
  const pendingAiFeedback = useAppSelector((state) => state.pendingAiFeedback);
  const running = job?.running ?? false;
  // 历史轮排版与统计只随日记和模型更新，流式增量仅重算当前轮。
  const timeline = useMemo(() => historyTimeline(session), [session]);
  const turns = useMemo(() => timeline.filter((item): item is ChatTurn => item.kind === "turn"), [timeline]);
  const settledIds = useMemo(() => new Set(turns.map((turn) => turn.id)), [turns]);
  const pending = useMemo(() => [...pendingAiFeedback.values()].filter(({ session_id }) =>
    session_id === session.session_id), [session.session_id, pendingAiFeedback]);
  const pendingTurnId = pending.find(({ turn_id, card }) =>
    card.kind !== "trial_observation" && !settledIds.has(turn_id))?.turn_id;
  const live = useMemo(() => {
    if (!job || !(running || (!job.settled && job.events.length > 0))) return undefined;
    const candidate = liveTurn(job.input, job.events, pendingTurnId, job.inputImages);
    return settledIds.has(candidate.id) ? undefined : candidate;
  }, [job, running, pendingTurnId, settledIds]);
  const { cards, historyCards, detachedCards } = useMemo(() => {
    const cards: DesktopAiFeedbackEvent[] = [];
    const historyCards = new Map<string, DesktopAiFeedbackEvent[]>();
    const detachedCards: DesktopAiFeedbackEvent[] = [];
    for (const item of pending) {
      if (item.turn_id === live?.id) cards.push(item);
      else if (!settledIds.has(item.turn_id)) detachedCards.push(item);
      else {
        const group = historyCards.get(item.turn_id) ?? [];
        group.push(item);
        historyCards.set(item.turn_id, group);
      }
    }
    return { cards, historyCards, detachedCards };
  }, [pending, live?.id, settledIds]);
  const historyStats = useMemo(() => computeTelemetry(turns, activeProfile), [turns, activeProfile]);
  const telemetry = useMemo(() => live?.usage.length
    ? computeTelemetry([live], activeProfile, historyStats) : historyStats, [live, activeProfile, historyStats]);
  const latestTurnErrorMsg = useMemo(() => {
    const blocks = turns.at(-1)?.blocks ?? [];
    for (let i = blocks.length - 1; i >= 0; i--) {
      const block = blocks[i];
      if (block.kind === "error") return block.message;
    }
  }, [turns]);
  const latestForkSeq = turns.at(-1)?.lastSeq;

  return { timeline, turns, live, cards, historyCards, detachedCards, telemetry, latestTurnErrorMsg, latestForkSeq };
}
