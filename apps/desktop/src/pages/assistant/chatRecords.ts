/** 将会话日记与流式增量映射为对话轮次、压缩检查点与左下角统计仪表数据。 */
import type { AiStreamDeltaEvent, TurnSnapshotRef } from "@/api/types";
import { formatTokens } from "./humanFormat";
import { DEFAULT_CONTEXT_WINDOW, inferMaxContextWindow } from "./modelCatalog";
import type {
  ImageAttachmentRef, SessionOpen, Usage, WorkingMemoryCard,
} from "./sessionTypes";

type ToolResult = Extract<AiStreamDeltaEvent, { kind: "tool_result" }>;

export interface TurnStepTool {
  toolName: string;
  status?: ToolResult["status"];
  durationMs?: number;
}

export interface TurnStepRecord {
  index: number;
  usage?: Usage | null;
  hasText: boolean;
  tools: TurnStepTool[];
}

export type ChatBlock =
  | {
    kind: "user";
    text: string;
    images?: ImageAttachmentRef[];
    localPreviews?: { name: string; dataUrl: string }[];
  }
  | { kind: "text"; text: string }
  | { kind: "incomplete"; message: string }
  | { kind: "reasoning"; text: string; durationMs?: number }
  | { kind: "error"; code: string; message: string; hint?: string | null }
  | {
    kind: "tool"; callId: string; toolName: string; arguments?: unknown;
    status?: ToolResult["status"]; artifactId?: string | null; content?: unknown;
    durationMs?: number;
  };

export interface ChatTurn {
  kind: "turn";
  id: string;
  blocks: ChatBlock[];
  usage: Usage[];
  steps: TurnStepRecord[];
  startSeq?: number;
  lastSeq?: number;
  userText: string;
  repairMode?: boolean;
  attachedRunId?: string;
  presetId?: string;
  userImages?: ImageAttachmentRef[];
  anchors: { snapshot: TurnSnapshotRef; canUndo: boolean }[];
}

export interface CompactionItem {
  kind: "compaction";
  seq: number;
  compactedThroughSeq: number;
  card: WorkingMemoryCard;
  createdAt: number;
}

export type ChatTimelineItem = ChatTurn | CompactionItem;

export const incompleteReply = {
  truncated: "回复已达到模型输出上限，内容未完。",
  content_filtered: "模型已过滤此回复，内容可能不完整。",
  incomplete: "模型提前结束回复，内容可能不完整。",
};

function replyNotice(text: string, reason?: string | null): string | undefined {
  if (reason === "length" || reason === "max_tokens") return incompleteReply.truncated;
  if (reason === "content_filter" || reason === "safety") return incompleteReply.content_filtered;
  if (text.endsWith(`\n[${incompleteReply.incomplete}]`)) return incompleteReply.incomplete;
}

const makeTurn = (id: string): ChatTurn => ({
  kind: "turn", id, blocks: [], usage: [], steps: [], userText: "", anchors: [],
});

function storeAnchor(turn: ChatTurn, snapshot: TurnSnapshotRef, canUndo: boolean) {
  turn.anchors = [
    ...turn.anchors.filter((item) => item.snapshot.instance_id !== snapshot.instance_id),
    { snapshot, canUndo },
  ];
}

function toolResult(
  turn: ChatTurn, callId: string, toolName: string, status: ToolResult["status"],
  artifactId: string | null, content?: unknown, durationMs?: number,
) {
  let call = turn.blocks.length - 1;
  for (; call >= 0; call--) {
    const item = turn.blocks[call];
    if (item.kind === "tool" && item.callId === callId && !item.status) break;
  }
  const prior = turn.blocks[call];
  const entry: ChatBlock = {
    kind: "tool", callId,
    toolName: prior?.kind === "tool" ? prior.toolName : toolName,
    arguments: prior?.kind === "tool" ? prior.arguments : undefined,
    status, artifactId, content, durationMs,
  };
  if (call === -1) turn.blocks.push(entry);
  else turn.blocks[call] = entry;
}

export function historyTimeline(session: SessionOpen): ChatTimelineItem[] {
  const items: ChatTimelineItem[] = [];
  const repairMode = session.events.some((event) => event.type === "repair_mode_enabled");
  const turns = new Map<string, ChatTurn>();
  const callStarts = new Map<string, { at: number; stepTool?: TurnStepTool }>();
  session.events.forEach((event, seq) => {
    if (event.type === "compaction") {
      items.push({
        kind: "compaction",
        seq,
        compactedThroughSeq: event.compacted_through_seq,
        card: event.summary_card,
        createdAt: event.created_at,
      });
      return;
    }
    if (!("turn_id" in event) || event.type === "turn_preset_applied"
      || event.type === "repair_mode_enabled" || event.type === "turn_profile_selected") return;
    let turn = turns.get(event.turn_id);
    if (!turn) {
      turn = makeTurn(event.turn_id);
      turns.set(event.turn_id, turn);
      items.push(turn);
    }
    if (event.type !== "turn_snapshot_ref" || items.at(-1) === turn || turn.lastSeq === undefined) {
      turn.lastSeq = seq;
    }
    switch (event.type) {
      case "user_input": {
        const activation = session.events[seq - 1];
        if (activation?.type === "turn_preset_applied" && activation.turn_id === event.turn_id) {
          turn.presetId = activation.id;
          turn.startSeq ??= seq - 1;
        } else {
          turn.startSeq ??= seq;
        }
        turn.userText = event.text;
        turn.repairMode = repairMode;
        turn.attachedRunId = event.attached_run_id ?? undefined;
        turn.userImages = event.images?.length ? event.images : undefined;
        turn.blocks.push({
          kind: "user",
          text: event.text,
          images: event.images?.length ? event.images : undefined,
        });
        break;
      }
      case "assistant_reasoning":
        turn.blocks.push({ kind: "reasoning", text: event.reasoning_content, durationMs: event.duration_ms });
        break;
      case "assistant_text": {
        const message = replyNotice(event.text, event.finish_reason);
        // Rust attaches the same notice to its last text delta and diary text.
        const marker = message && `\n[${message}]`;
        const text = marker && event.text.endsWith(marker) ? event.text.slice(0, -marker.length) : event.text;
        if (text) turn.blocks.push({ kind: "text", text });
        if (message) turn.blocks.push({ kind: "incomplete", message });
        if (event.usage) turn.usage.push(event.usage);
        turn.steps.push({
          index: turn.steps.length + 1,
          usage: event.usage,
          hasText: Boolean(text),
          tools: [],
        });
        break;
      }
      case "tool_call": {
        turn.blocks.push({ kind: "tool", callId: event.call_id, toolName: event.tool_name, arguments: event.arguments });
        let step = turn.steps.at(-1);
        if (!step) {
          step = { index: 1, hasText: false, tools: [] };
          turn.steps.push(step);
        }
        const stTool: TurnStepTool = { toolName: event.tool_name };
        step.tools.push(stTool);
        callStarts.set(`${event.turn_id}:${event.call_id}:${event.call_index}`, {
          at: event.created_at,
          stepTool: stTool,
        });
        break;
      }
      case "tool_result": {
        const key = `${event.turn_id}:${event.call_id}:${event.call_index}`;
        const started = callStarts.get(key);
        const dur = started && event.created_at >= started.at ? event.created_at - started.at : undefined;
        if (started?.stepTool) {
          started.stepTool.status = event.status;
          started.stepTool.durationMs = dur;
        }
        callStarts.delete(key);
        toolResult(turn, event.call_id, "工具", event.status, event.artifact_id, event.content, dur);
        break;
      }
      case "turn_snapshot_ref": {
        const latest = session.latest_turn_snapshot_ref;
        const undone = Boolean((event as TurnSnapshotRef & { undone?: boolean }).undone);
        storeAnchor(
          turn, event,
          session.can_undo && latest?.turn_id === turn.id
            && latest.snapshot_id === event.snapshot_id
            && !event.interrupted_by_external_write && !undone,
        );
        break;
      }
      case "turn_error":
        turn.blocks.push({ kind: "error", code: event.code, message: event.message, hint: event.hint });
        break;
    }
  });
  return items;
}

export function liveTurn(
  input: string,
  events: AiStreamDeltaEvent[],
  fallbackId?: string,
  localPreviews?: { name: string; dataUrl: string }[],
): ChatTurn {
  const turn = makeTurn(events[0]?.turn_id ?? fallbackId ?? "pending");
  turn.userText = input;
  turn.blocks.push({
    kind: "user",
    text: input,
    localPreviews: localPreviews?.length ? localPreviews : undefined,
  });
  for (const event of events) {
    switch (event.kind) {
      case "text":
      case "reasoning": {
        const previous = turn.blocks.at(-1);
        if (previous?.kind === event.kind) previous.text += event.delta;
        else turn.blocks.push({ kind: event.kind, text: event.delta });
        break;
      }
      case "usage":
        turn.usage.push(event);
        break;
      case "tool_call":
        turn.blocks.push({ kind: "tool", callId: event.call_id, toolName: event.tool_name });
        break;
      case "tool_result":
        toolResult(turn, event.call_id, event.tool_name || "工具", event.status, event.artifact_id);
        break;
      case "turn_snapshot_ref": {
        const undone = Boolean((event.turn_snapshot_ref as TurnSnapshotRef & { undone?: boolean }).undone);
        storeAnchor(turn, event.turn_snapshot_ref, event.can_undo && !undone);
        break;
      }
    }
  }
  return turn;
}

export interface SessionTelemetry {
  promptTokens: number;
  completionTokens: number;
  totalTokens: number;
  cacheHitTokens: number;
  cacheMissTokens: number;
  cachePct: number | null;
  ctxUsedTokens: number;
  ctxWindow: number;
  ctxPct: number | null;
  costLabel: string;
  savedCostLabel: string;
  costDetail: string;
}

export const EMPTY_TELEMETRY: SessionTelemetry = {
  promptTokens: 0,
  completionTokens: 0,
  totalTokens: 0,
  cacheHitTokens: 0,
  cacheMissTokens: 0,
  cachePct: null,
  ctxUsedTokens: 0,
  ctxWindow: DEFAULT_CONTEXT_WINDOW,
  ctxPct: null,
  costLabel: "¥0.00",
  savedCostLabel: "",
  costDetail: "尚无用量记录",
};

const LOCAL_HOST_RE = /^https?:\/\/(localhost|127\.0\.0\.1|\[::1\]|0\.0\.0\.0|host\.docker\.internal)(:\d+)?(\/|$)/i;

/** 按常见模型公开价格（人民币 / 百万 Token：缓存命中、未命中输入、输出）估算参考费用。 */
function inferCnyRates(modelId: string): readonly [number, number, number] {
  const low = modelId.toLowerCase();
  if (low.includes("deepseek") && low.includes("pro")) return [0.4, 4.0, 12.0];
  if (low.includes("deepseek") && (low.includes("flash") || low.includes("v4"))) return [0.04, 2.0, 8.0];
  if (low.includes("deepseek")) return [0.2, 2.0, 3.0];
  if (low.includes("claude")) return [2.2, 22.0, 110.0];
  if (low.includes("mini") || low.includes("flash") || low.includes("haiku")) return [0.7, 2.8, 11.2];
  if (low.includes("gpt") || /^o[134]\b/.test(low)) return [3.6, 14.4, 57.6];
  return [0.2, 2.0, 3.0];
}

function formatCnyCost(amount: number): string {
  if (amount <= 0) return "¥0.00";
  if (amount < 0.0001) return "<¥0.0001";
  if (amount < 0.01) return `¥${amount.toFixed(4)}`;
  if (amount < 1) return `¥${amount.toFixed(3)}`;
  return `¥${amount.toFixed(2)}`;
}

export function computeTelemetry(
  turns: readonly ChatTurn[],
  profile?: { context_window?: number; model_id?: string; base_url?: string },
  history = EMPTY_TELEMETRY,
): SessionTelemetry {
  const inferred = profile?.model_id ? inferMaxContextWindow(profile.model_id) : null;
  const ctxWindow = profile?.context_window || inferred || DEFAULT_CONTEXT_WINDOW;
  let { promptTokens, completionTokens, totalTokens, cacheHitTokens, cacheMissTokens, ctxUsedTokens: lastTotal } = history;
  for (const turn of turns) {
    for (const u of turn.usage) {
      const hit = u.prompt_cache_hit_tokens ?? u.cached_tokens ?? 0;
      const miss = u.prompt_cache_miss_tokens ?? Math.max(0, u.prompt_tokens - hit);
      promptTokens += u.prompt_tokens;
      completionTokens += u.completion_tokens;
      totalTokens += u.total_tokens;
      cacheHitTokens += hit;
      cacheMissTokens += miss;
      lastTotal = u.total_tokens;
    }
  }
  const cachePct = promptTokens > 0
    ? Math.min(100, Math.round((cacheHitTokens / promptTokens) * 100))
    : null;
  const ctxPct = lastTotal > 0 && ctxWindow > 0
    ? Math.min(100, Math.round((lastTotal / ctxWindow) * 100))
    : null;

  const isLocal = Boolean(profile?.base_url && LOCAL_HOST_RE.test(profile.base_url.trim()));
  let costLabel = "¥0.00";
  let savedCostLabel = "";
  let costDetail = "尚无用量记录";
  if (isLocal) {
    costLabel = "本地免费";
    costDetail = "本地模型接口不产生云端费用";
  } else if (totalTokens > 0) {
    const [hitRate, missRate, outRate] = inferCnyRates(profile?.model_id ?? "");
    const cny = (cacheHitTokens * hitRate + cacheMissTokens * missRate + completionTokens * outRate) / 1_000_000;
    const saved = (cacheHitTokens * Math.max(0, missRate - hitRate)) / 1_000_000;
    costLabel = formatCnyCost(cny);
    savedCostLabel = saved > 0 ? `省 ${formatCnyCost(saved)}` : "";
    const savedSuffix = savedCostLabel ? ` · 缓存${savedCostLabel}` : "";
    costDetail = `参考估算 · 命中 ${formatTokens(cacheHitTokens)} / 未命中 ${formatTokens(cacheMissTokens)} / 输出 ${formatTokens(completionTokens)}${savedSuffix}`;
  }

  return {
    promptTokens,
    completionTokens,
    totalTokens,
    cacheHitTokens,
    cacheMissTokens,
    cachePct,
    ctxUsedTokens: lastTotal,
    ctxWindow,
    ctxPct,
    costLabel,
    savedCostLabel,
    costDetail,
  };
}
