/** 七个桌面事件和审批补查响应的 Rust 序列化契约。 */
export interface TaskProgressItem {
  task_id: string;
  label: string;
  completed_bytes: number;
  total_bytes: number;
  speed_bytes_per_sec: number;
  completed_files: number;
  total_files: number;
  status: string;
}

export interface TaskProgressBatch {
  tasks: TaskProgressItem[];
  dropped_frames: number;
}

export interface McLogBatch {
  run_id: string;
  seq: number;
  dropped_frames: number;
  lines: string[];
}

export type RunState = "STARTING" | "RUNNING" | "EXITED";

export interface McProcessStateEvent {
  run_id: string;
  instance_id: string;
  state: RunState;
  exit_code?: number;
  message?: string;
}

export interface AppCapabilitiesEvent {
  features: Record<string, boolean>;
  ui_slots: { slot: string; widget_id: string; order: number }[];
}

export interface TurnSnapshotRef {
  turn_id: string;
  snapshot_id: string;
  instance_id: string;
  base_rev: number;
  last_rev: number;
  interrupted_by_external_write: boolean;
  target_fingerprints: Record<string, string | null>;
}

type ToolResultStatus =
  | "OK" | "ERROR" | "INTERRUPTED" | "APPROVAL_DENIED" | "APPROVAL_TIMEOUT" | "CANCELLED";

interface UsageStats {
  prompt_tokens: number;
  completion_tokens: number;
  total_tokens: number;
  prompt_cache_hit_tokens: number | null;
  cached_tokens: number | null;
}

interface ToolCallIdentity {
  tool_name: string;
  call_id: string;
  call_index: number;
}

export type AiStreamDeltaEvent = { session_id: string; turn_id: string } & (
  | { kind: "text" | "reasoning"; delta: string }
  | ({ kind: "usage" } & UsageStats)
  | ({ kind: "tool_call" } & ToolCallIdentity)
  | ({ kind: "tool_result"; status: ToolResultStatus; artifact_id: string | null } & ToolCallIdentity)
  | { kind: "turn_snapshot_ref"; turn_snapshot_ref: TurnSnapshotRef; can_undo: boolean }
);

export interface DesktopL3ApprovalEvent {
  request_id: string;
  channel: "desktop_ui" | "local_http_api" | "offline_cli";
  command: string;
  target_summary: string;
  risk_summary: string;
  fixed_timeout_secs: number;
}

export type L3Decision = "Approved" | "Denied" | "Timeout";
export type FeedbackDecision = "approved" | "denied" | "timeout" | "cancelled" | "interrupted";

type CloneVerificationStatus = "verified_full" | "unverified_partial_selection" | "not_trial_verified";

interface CloneVerification {
  verification_status: CloneVerificationStatus;
  warning_zh: string | null;
}

interface CloneDiffReport extends CloneVerification {
  clone_id: string;
  source_instance_id: string;
  base_mutation_rev: number;
  current_formal_rev: number;
  has_conflicts: boolean;
  trial_verified: boolean;
  entries: {
    rel_path: string;
    kind: "added" | "modified" | "deleted";
    base_sha256: string | null;
    clone_sha256: string | null;
    current_formal_sha256: string | null;
    conflicts_with_formal: boolean;
  }[];
}

type AiCard =
  | { kind: "approval"; card: { tool_name: string; target_summary: string; risk_summary: string } }
  | { kind: "blueprint"; card: { title: string; mc_version: string; loader: string; steps: string[] } }
  | {
    kind: "clone_diff";
    card: { report: CloneDiffReport; selection: CloneVerification & { selected_paths: string[] } };
  }
  | { kind: "circuit_breaker"; card: { message: string; extra_turns: number | null } };

export interface DesktopAiFeedbackEvent {
  request_id: string;
  session_id: string;
  turn_id: string;
  card: AiCard;
}

export interface PendingApprovalsSnapshot {
  l3: DesktopL3ApprovalEvent[];
  ai_feedback: DesktopAiFeedbackEvent[];
}

interface EventPayloads {
  "task.progress_batch": TaskProgressBatch;
  "mc.log_batch": McLogBatch;
  "mc.process_state": McProcessStateEvent;
  "app.capabilities": AppCapabilitiesEvent;
  "ai.stream_delta": AiStreamDeltaEvent;
  "desktop.l3_approval_requested": DesktopL3ApprovalEvent;
  "ai.feedback_requested": DesktopAiFeedbackEvent;
}

export type DmcEventTopic = keyof EventPayloads;

export type DmcEventEnvelope<Topic extends DmcEventTopic = DmcEventTopic> = {
  [T in Topic]: { topic: T; payload: EventPayloads[T] };
}[Topic];
