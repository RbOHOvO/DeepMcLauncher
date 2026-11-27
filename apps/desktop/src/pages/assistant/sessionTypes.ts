/** 描述 Rust 会话日记、执行状态和前端本地会话标签。 */
import type { AiStreamDeltaEvent, TurnSnapshotRef } from "@/api/types";

export type SessionScope = { kind: "global" } | { kind: "instance"; instance_id: string };
export interface ForkOrigin { session_id: string; from_seq: number }
export interface SessionSummary {
  session_id: string;
  scope: SessionScope;
  created_at: number;
  modified_at: number;
  event_count: number;
  forked_from: ForkOrigin | null;
  last_user_preview: string | null;
}
export type Usage = Pick<Extract<AiStreamDeltaEvent, { kind: "usage" }>,
  "prompt_tokens" | "completion_tokens" | "total_tokens" | "prompt_cache_hit_tokens" | "cached_tokens">;
type ToolStatus = Extract<AiStreamDeltaEvent, { kind: "tool_result" }>["status"];
type FeedbackDecision = import("@/api/types").FeedbackDecision;

export type DiaryEvent =
  | ({ type: "session_meta"; forked_from: ForkOrigin | null } & Pick<SessionSummary, "session_id" | "scope" | "created_at">)
  | { type: "session_context"; snapshot: unknown }
  | { type: "user_input"; turn_id: string; text: string; attached_run_id: string | null; created_at: number }
  | { type: "assistant_reasoning"; turn_id: string; reasoning_content: string; duration_ms: number; redacted: boolean; created_at: number }
  | { type: "assistant_text"; turn_id: string; text: string; usage: Usage | null; created_at: number }
  | { type: "tool_call"; turn_id: string; call_id: string; call_index: number; tool_name: string; arguments: unknown; created_at: number }
  | { type: "tool_result"; turn_id: string; call_id: string; call_index: number; status: ToolStatus; synthetic: boolean;
      content: unknown; artifact_id: string | null; created_at: number }
  | { type: "compaction"; summary_card: unknown; compacted_through_seq: number; created_at: number }
  | { type: "feedback_requested"; turn_id: string; request_id: string; card_kind: string; payload: unknown; created_at: number }
  | { type: "feedback_resolved"; turn_id: string; request_id: string; decision: FeedbackDecision;
      selected_items: string[] | null; created_at: number }
  | ({ type: "turn_snapshot_ref" } & TurnSnapshotRef);

export interface SessionOpen {
  session_id: string;
  scope: SessionScope;
  events: DiaryEvent[];
  latest_turn_snapshot_ref: TurnSnapshotRef | null;
  can_undo: boolean;
}
export interface SessionFork {
  session_id: string;
  scope: SessionScope;
  source_session_id: string;
  from_seq: number;
  events: DiaryEvent[];
}
export interface TurnOutcome {
  turn_id: string;
  text: string;
  usage: Usage[];
  status: { kind: "completed" | "cancelled" | "stopped_by_feedback" | "stopped_turn_limit" | "stopped_no_progress";
    decision?: FeedbackDecision };
  turn_snapshot_refs: TurnSnapshotRef[];
}
export interface UndoResult {
  outcome: { status: "rolled_back" } | { status: "interrupted_by_external_write"; message: string };
  turn_snapshot_ref: TurnSnapshotRef;
}

export interface SessionLabel { title?: string; pinned?: boolean; archived?: boolean }

export function sessionKey(scope: SessionScope, id: string): string {
  return scope.kind === "global" ? `global:${id}` : `instance:${scope.instance_id}:${id}`;
}
