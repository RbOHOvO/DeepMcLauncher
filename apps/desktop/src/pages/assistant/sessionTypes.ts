/** 助手会话日记、权限模式与撤回状态契约。 */
import type { AiStreamDeltaEvent, TurnSnapshotRef } from "@/api/types";

export type HarnessMode = "default" | "plan" | "auto_edit";
export type ReasoningEffort = "auto" | "off" | "low" | "high" | "max";
export type SessionScope = { kind: "global" } | { kind: "instance"; instance_id: string };
export type PresetScope = "all" | "instance" | "global";
export type PresetInput = {
  id: string; name: string; cmd: string; system_template: string; scope?: PresetScope;
};
export type PresetEntry = PresetInput & {
  scope: PresetScope; template_revision: number; builtin: boolean; enabled: boolean;
};
export interface PresetList { revision: number; presets: PresetEntry[] }
export type PresetUpsert =
  | { expected_revision: number; preset: PresetInput }
  | { expected_revision: number; id: string; enabled: boolean };

export interface ForkOrigin { session_id: string; from_seq: number }

export interface SessionLabel {
  title?: string;
  pinned?: boolean;
  archived?: boolean;
}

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
  "prompt_tokens" | "completion_tokens" | "total_tokens" | "prompt_cache_hit_tokens" | "prompt_cache_miss_tokens" | "cached_tokens">;
type ToolStatus = Extract<AiStreamDeltaEvent, { kind: "tool_result" }>["status"];
type FeedbackDecision = import("@/api/types").FeedbackDecision;

export interface WorkingMemoryCard {
  current_instance: string | null;
  active_clone: string | null;
  active_runs: string[];
  core_problem_and_inspection: string;
  tried_and_failed: string[];
  next_plan: string;
}

export interface ImageAttachmentRef {
  attachment_id: string;
  mime_type: string;
  file_name: string;
  size_bytes: number;
  width?: number;
  height?: number;
}

export interface ImageUploadInput {
  mime_type: string;
  data_base64: string;
  file_name?: string;
  width?: number;
  height?: number;
}

export interface PendingImage extends ImageUploadInput {
  id: string;
  data_url: string;
  size_bytes: number;
}

export interface SessionSearchHit {
  session_id: string;
  scope: SessionScope;
  scope_name: string;
  modified_at: number;
  match_count: number;
  matched_turn_id: string | null;
  matched_role: "user" | "assistant" | "error" | "tool" | string;
  snippet: string;
  last_user_preview: string | null;
}

export interface MemorySnapshot {
  global_memory: string;
  global_bytes: number;
  global_max_bytes: number;
  global_total_bytes: number;
  global_truncated: boolean;
  global_sha256: string | null;
  global_contains_redactions: boolean;
  instance_id: string | null;
  instance_notes: string | null;
  instance_bytes: number;
  instance_max_bytes: number;
  instance_total_bytes: number;
  instance_truncated: boolean;
  instance_sha256: string | null;
  instance_contains_redactions: boolean;
}

export interface MemoryReceipt {
  saved: boolean;
  scope: "global" | "instance";
  instance_id: string | null;
  bytes: number;
  sha256: string | null;
  before_rev?: number;
  after_rev?: number;
  snapshot_id?: string | null;
}

export type DiaryEvent =
  | ({ type: "session_meta"; forked_from: ForkOrigin | null } & Pick<SessionSummary, "session_id" | "scope" | "created_at">)
  | { type: "turn_profile_selected"; turn_id: string; profile_id: string }
  | { type: "repair_mode_enabled"; turn_id: string; instance_id?: string; created_at: number }
  | { type: "turn_preset_applied"; turn_id: string; id: string; template_revision: number; instruction: string }
  | { type: "session_context"; snapshot: unknown }
  | {
    type: "user_input"; turn_id: string; text: string; attached_run_id: string | null;
    images?: ImageAttachmentRef[]; created_at: number;
  }
  | { type: "assistant_reasoning"; turn_id: string; reasoning_content: string; duration_ms: number; redacted: boolean; created_at: number }
  | { type: "assistant_text"; turn_id: string; text: string; finish_reason?: string | null; usage: Usage | null; created_at: number }
  | { type: "tool_call"; turn_id: string; call_id: string; call_index: number; tool_name: string; arguments: unknown; created_at: number }
  | { type: "tool_result"; turn_id: string; call_id: string; call_index: number; status: ToolStatus; synthetic: boolean;
      content: unknown; artifact_id: string | null; created_at: number }
  | { type: "compaction"; summary_card: WorkingMemoryCard; compacted_through_seq: number; created_at: number }
  | { type: "feedback_requested"; turn_id: string; request_id: string; card_kind: string; payload: unknown; created_at: number }
  | { type: "feedback_resolved"; turn_id: string; request_id: string; decision: FeedbackDecision;
      selected_items: string[] | null; created_at: number }
  | ({ type: "turn_snapshot_ref" } & TurnSnapshotRef)
  | { type: "turn_error"; turn_id: string; code: string; message: string; hint?: string | null; created_at: number };

export interface SessionOpen {
  session_id: string;
  scope: SessionScope;
  events: DiaryEvent[];
  latest_turn_snapshot_ref: TurnSnapshotRef | null;
  recovering?: true;
  can_undo: boolean;
}
export interface SessionFork {
  session_id: string;
  scope: SessionScope;
  source_session_id: string;
  from_seq: number;
  events: DiaryEvent[];
}
export interface CompactResult {
  session_id: string;
  compacted: boolean;
  event_count: number;
  summary_card?: WorkingMemoryCard | null;
  message: string;
}
export interface TurnOutcome {
  turn_id: string;
  text: string;
  usage: Usage[];
  status: { kind: "completed" | "cancelled" | "stopped_by_feedback" | "stopped_turn_limit" | "stopped_no_progress"
    | "truncated" | "content_filtered" | "incomplete";
    decision?: FeedbackDecision };
  turn_snapshot_refs: TurnSnapshotRef[];
}
export interface UndoResult {
  outcome: { status: "rolled_back" } | { status: "interrupted_by_external_write"; message: string };
  turn_snapshot_ref: TurnSnapshotRef;
}

export interface ToolDescriptor {
  command: string;
  tool_name: string;
  description: string;
  access_mode: "read_only" | "mutating";
}

export function sessionKey(scope: SessionScope, id: string): string {
  return scope.kind === "global" ? `global:${id}` : `instance:${scope.instance_id}:${id}`;
}
