/** 将日记与流增量映射到对话块、工具结账和模型用量。 */
import type { AiStreamDeltaEvent, TurnSnapshotRef } from "@/api/types";
import type { SessionOpen, Usage } from "./sessionTypes";

type ToolResult = Extract<AiStreamDeltaEvent, { kind: "tool_result" }>;
export type ChatBlock =
  | { kind: "user" | "text" | "reasoning"; text: string; seq?: number }
  | { kind: "tool"; callId: string; toolName: string; status?: ToolResult["status"];
      artifactId?: string | null; content?: unknown };
export interface ChatTurn {
  id: string;
  blocks: ChatBlock[];
  usage: Usage[];
  steps: number;
  anchors: { snapshot: TurnSnapshotRef; canUndo: boolean }[];
}

const makeTurn = (id: string): ChatTurn => ({ id, blocks: [], usage: [], steps: 0, anchors: [] });

function storeAnchor(turn: ChatTurn, snapshot: TurnSnapshotRef, canUndo: boolean) {
  turn.anchors = [...turn.anchors.filter((item) => item.snapshot.instance_id !== snapshot.instance_id), { snapshot, canUndo }];
}

function toolResult(turn: ChatTurn, callId: string, toolName: string, status: ToolResult["status"],
  artifactId: string | null, content?: unknown) {
  let call = turn.blocks.length - 1;
  for (; call >= 0; call--) {
    const item = turn.blocks[call];
    if (item.kind === "tool" && item.callId === callId && !item.status) break;
  }
  const prior = turn.blocks[call];
  const entry: ChatBlock = { kind: "tool", callId, toolName: prior?.kind === "tool" ? prior.toolName : toolName,
    status, artifactId, content };
  if (call === -1) turn.blocks.push(entry);
  else turn.blocks[call] = entry;
}

export function historyTurns(session: SessionOpen): ChatTurn[] {
  const turns = new Map<string, ChatTurn>();
  session.events.forEach((event, seq) => {
    if (!("turn_id" in event)) return;
    const turn = turns.get(event.turn_id) ?? makeTurn(event.turn_id);
    turns.set(event.turn_id, turn);
    switch (event.type) {
      case "user_input":
        turn.blocks.push({ kind: "user", text: event.text, seq });
        break;
      case "assistant_reasoning":
        turn.blocks.push({ kind: "reasoning", text: event.reasoning_content, seq });
        break;
      case "assistant_text":
        if (event.text) turn.blocks.push({ kind: "text", text: event.text, seq });
        if (event.usage) turn.usage.push(event.usage);
        turn.steps++;
        break;
      case "tool_call":
        turn.blocks.push({ kind: "tool", callId: event.call_id, toolName: event.tool_name });
        break;
      case "tool_result":
        toolResult(turn, event.call_id, "工具", event.status, event.artifact_id, event.content);
        break;
      case "turn_snapshot_ref": {
        const latest = session.latest_turn_snapshot_ref;
        storeAnchor(turn, event, session.can_undo && latest?.turn_id === turn.id
          && latest.snapshot_id === event.snapshot_id && !event.interrupted_by_external_write);
        break;
      }
    }
  });
  return [...turns.values()];
}

export function liveTurn(input: string, events: AiStreamDeltaEvent[], fallbackId?: string): ChatTurn {
  const turn = makeTurn(events[0]?.turn_id ?? fallbackId ?? "pending");
  turn.blocks.push({ kind: "user", text: input });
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
        if (event.call_index === 0) turn.steps++;
        turn.blocks.push({ kind: "tool", callId: event.call_id, toolName: event.tool_name });
        break;
      case "tool_result":
        toolResult(turn, event.call_id, event.tool_name || "工具", event.status, event.artifact_id);
        break;
      case "turn_snapshot_ref":
        storeAnchor(turn, event.turn_snapshot_ref, event.can_undo);
        break;
    }
  }
  turn.steps = Math.max(turn.steps, turn.usage.length);
  return turn;
}
