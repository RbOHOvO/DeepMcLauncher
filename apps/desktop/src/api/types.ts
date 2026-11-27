/** Rust 序列化的桌面命令、配置、版本与运行时数据契约。 */
export type ErrorCode =
  | "INVALID_PARAMS" | "NOT_FOUND" | "PROCESS_NOT_FOUND" | "NETWORK_ERROR"
  | "HASH_MISMATCH" | "DISK_FULL" | "AUTH_FAILED" | "CREDENTIALS_INSECURE_PERMISSIONS"
  | "INSTANCE_BUSY" | "CLONE_BASE_CONFLICT" | "CONFLICT" | "ROLLBACK_MISSING_FILES"
  | "DEP_CONFLICT" | "PAUSED_NO_MIRROR" | "SANDBOX_VIOLATION" | "CONFIRMATION_REQUIRED"
  | "GUI_NOT_CONNECTED" | "APPROVAL_DENIED" | "APPROVAL_TIMEOUT" | "CANCELLED"
  | "INTERRUPTED" | "INTERNAL_ERROR";

export interface DmcError {
  code: ErrorCode;
  message: string;
  retryable: boolean;
  hint?: string;
}

export interface CallResponse<T = unknown> {
  ok: boolean;
  result?: T;
  error?: DmcError;
}

export interface MirrorEntry {
  enabled: boolean;
  priority: number;
}

export interface MirrorSettings {
  bmclapi: MirrorEntry;
  mojang: MirrorEntry;
  priority_order: string[];
}

export interface NetworkSettings {
  doh_enabled: boolean;
  doh_url?: string;
  proxy_kind: "direct" | "system" | "http" | "socks5";
  proxy_host?: string;
  proxy_port?: number;
  proxy_cred_key?: string;
  max_concurrency: number;
  speed_limit_bytes_per_sec?: number;
  user_agent: string;
}

export type ReasoningReplayPolicy =
  | "auto" | "preserve_across_turns_with_tools" | "current_user_turn_only" | "omit";

export interface AiProfileMeta {
  id: string;
  name: string;
  base_url: string;
  model_id: string;
  cred_key: string;
  role: string;
  context_window: number;
  reasoning_replay_policy: ReasoningReplayPolicy;
  is_active: boolean;
}

export interface AiProfileSafeView extends Omit<AiProfileMeta, "cred_key"> {
  has_api_key: boolean;
}

export interface UiSettings {
  theme: string;
  accent: string;
  fun_kaomoji: boolean;
  paper_grain: boolean;
  reduce_motion: boolean;
}

export type AccountKind = "offline" | "microsoft" | "yggdrasil";

export interface AccountRecord {
  id: string;
  kind: AccountKind;
  username: string;
  uuid: string;
  yggdrasil_api_url?: string;
  cred_key?: string;
  skin_url?: string;
  ms_client_id?: string;
  updated_at: string;
}

export interface AccountList {
  accounts: AccountRecord[];
  default_account_id: string | null;
}

export interface AppConfig {
  schema_version: number;
  data_root?: string;
  mirrors: MirrorSettings;
  network: NetworkSettings;
  accounts: AccountRecord[];
  default_account_id?: string;
  ai_enabled: boolean;
  ai_profiles: AiProfileMeta[];
  ui: UiSettings;
}

export type LoaderKind = "vanilla" | "fabric" | "neoforge" | "forge" | "quilt";

export interface GameSpec {
  mc_version: string;
  loader: LoaderKind;
  loader_version: string;
}

export interface RuntimeSpec {
  java_mode: "auto" | "custom";
  java_path: string;
  memory_mode: "auto" | "fixed";
  max_memory_mb: number;
  extra_jvm_args: string[];
  window_width: number;
  window_height: number;
  fullscreen: boolean;
  window_title: string;
  quick_play_server: string;
  launcher_behavior: "keep" | "minimize" | "hide";
}

export interface InstanceRecord {
  schema_version: number;
  id: string;
  name: string;
  group: string;
  starred: boolean;
  icon: string;
  mutation_rev: number;
  created_at: string;
  game: GameSpec;
  runtime: RuntimeSpec;
  account: { override_account_id: string };
  hooks: { pre_launch: string; post_exit: string };
  stats: { play_time_sec: number; last_played_at?: string };
}

export interface JavaRuntime {
  path: string;
  major_version: number;
  full_version: string;
  arch: "arm64" | "x86_64";
  vendor: string;
  managed_by_dmc: boolean;
}

export interface LaunchHandle {
  run_id: string;
  instance_id: string;
  pid: number;
  log_file: string;
  started_at: number;
}

export type InstanceSubdirKind =
  | "root" | "mods" | "config" | "saves" | "logs" | "crash_reports"
  | "screenshots" | "resource_packs" | "shader_packs";

export interface DiskSpace {
  disks: { name: string; mount_point: string; available_bytes: number; total_bytes: number }[];
  app_dir: string | null;
  data_root: string | null;
  trash_bytes: number;
}

export interface ZhModSearchHit {
  modrinth_slug: string | null;
  curseforge_id: number | null;
  mcmod_id: number | null;
  en_name: string;
  zh_name: string;
  aliases: string;
  updated_at: string;
  score: number;
}

export type {
  AiStreamDeltaEvent, AppCapabilitiesEvent, DesktopAiFeedbackEvent, DesktopL3ApprovalEvent,
  DmcEventEnvelope, DmcEventTopic, FeedbackDecision, L3Decision, McLogBatch,
  McProcessStateEvent, PendingApprovalsSnapshot, RunState, TaskProgressBatch, TaskProgressItem,
  TurnSnapshotRef,
} from "./eventTypes";
