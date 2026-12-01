//! 桌面事件和审批补查响应的 Rust 序列化契约。
export interface TaskProgressItem {
  task_id: string;
  label: string;
  instance_id?: string;
  call_id?: string;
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

export interface ActiveTasksSnapshot {
  tasks: TaskProgressItem[];
  installing_instances: string[];
}

export interface McLogBatch {
  clone_id?: string;
  run_id: string;
  seq: number;
  dropped_frames: number;
  lines: string[];
}

export type RunState = "STARTING" | "RUNNING" | "EXITED";

export interface McProcessStateEvent {
  clone_id?: string;
  stop_reason?: string;
  run_id: string;
  instance_id: string;
  state: RunState;
  exit_code?: number;
  message?: string;
}

export interface ActiveRunRecord extends McProcessStateEvent {
  is_clone: boolean;
  pid?: number;
  started_at: number;
  updated_at: number;
  stopped_by_user: boolean;
}

export interface AppCapabilitiesEvent {
  dropped_frames?: number;
  state_loss?: boolean;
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
  prompt_cache_miss_tokens?: number | null;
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

export type LaunchStage = "auth" | "java" | "verify_files" | "natives" | "spawn" | "loading" | "window_ready" | "failed" | "cancelled";

export interface McLaunchStageEvent {
  instance_id: string;
  run_id?: string;
  stage: LaunchStage;
  failed?: boolean;
  progress: number;
  label_zh: string;
}

export interface CloseGuardRequest {
  active_count: number;
  labels: string[];
}

export interface DesktopL3ApprovalEvent {
  request_id: string;
  channel: string;
  origin_session_id?: string;
  origin_turn_id?: string;
  require_typed_confirmation?: boolean;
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

export type TrialChoice = "reproduced" | "not_reproduced" | "inconclusive";
export interface TrialObservationEvent {
  request_id: string;
  session_id: string;
  turn_id: string;
  card: {
    kind: "trial_observation";
    card: {
      clone_id: string;
      campaign_id: string;
      expected_revision: number;
      trial_id: string;
      trial_run_id: string;
      choices: [TrialChoice, TrialChoice, TrialChoice];
    };
  };
}

type AiCard =
  | TrialObservationEvent["card"]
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
  "desktop.open_modpack": { path: string };
  "desktop.close_requested": CloseGuardRequest;
  "mc.launch_stage": McLaunchStageEvent;
  "mc.log_batch": McLogBatch;
  "mc.process_state": McProcessStateEvent;
  "app.capabilities": AppCapabilitiesEvent;
  "instance.inventory_changed": { instance_id: string; change: string };
  "config.changed": Record<string, unknown>;
  "ai.stream_delta": AiStreamDeltaEvent;
  "desktop.l3_approval_requested": DesktopL3ApprovalEvent;
  "ai.feedback_requested": DesktopAiFeedbackEvent;
}

export type DmcEventTopic = keyof EventPayloads;

export type DmcEventEnvelope<Topic extends DmcEventTopic = DmcEventTopic> = {
  [T in Topic]: { topic: T; payload: EventPayloads[T] };
}[Topic];
