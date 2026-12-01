/** 桌面命令协议的公共类型入口，集中导出以保持调用方的导入路径稳定。 */
export type PickPathKind = "modpack_file" | "java_executable" | "directory" | "crash_zip_save";
export interface PickedPathResult {
  path: string;
  ticket_id?: string;
}
export type DesktopCloseAction = "cancel_and_exit" | "continue_in_background";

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
  rolled_back?: boolean;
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

export interface MicrosoftAuthStatus {
  configured: boolean;
  source: "config" | "env" | "builtin" | "none";
  custom_client_id?: string | null;
}

export interface AccountList {
  accounts: AccountRecord[];
  default_account_id: string | null;
  microsoft_auth?: MicrosoftAuthStatus;
}

export interface AppConfig {
  schema_version: number;
  data_root?: string;
  mirrors: MirrorSettings;
  network: NetworkSettings;
  accounts: AccountRecord[];
  default_account_id?: string;
  ms_client_id?: string;
  default_memory_mb?: number;
  update_feed_url?: string;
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
  memory_mode: "global" | "auto" | "fixed";
  max_memory_mb: number;
  extra_jvm_args: string[];
  window_width: number;
  window_height: number;
  fullscreen: boolean;
  window_title: string;
  quick_play_server: string;
  /** Current core settings use launcher_behavior; accept after_launch on version records as well. */
  launcher_behavior?: "keep" | "minimize" | "hide";
  after_launch?: "keep" | "minimize" | "hide";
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

export type NetworkConfigPatch = {
  [K in keyof NetworkSettings]?: NetworkSettings[K] | null;
};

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

export type SuggestedActionKind =
  | "increase_heap" | "tune_jvm_arguments" | "auto_select_java" | "install_missing_dependency"
  | "upgrade_loader" | "disable_older_mod" | "trash_and_redownload" | "check_mod_compatibility"
  | "update_gpu_driver" | "add_first_thread_argument" | "use_rosetta_java" | "close_duplicate_game"
  | "restore_save_backup" | "open_config" | "restore_snapshot" | "check_native_driver";

export interface SuggestedAction { kind: SuggestedActionKind; label_zh: string }

export interface CrashFinding {
  rule_id: string; title: string; summary_zh: string; detail_zh: string;
  evidence: string[]; suggested_actions: SuggestedAction[]; extracted?: Record<string, string>;
}

export interface CrashReport {
  summary_zh: string;
  findings: CrashFinding[];
  suspect_mods: {
    mod_id: string; file_name: string; confidence_label: string; hit_count: number; matched_frames: string[];
  }[];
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

export type * from "./marketTypes";

export interface SaveSummary {
  name: string;
  rel_path: string;
  size_bytes: number;
  modified_at: number | null;
  has_level_dat: boolean;
  has_session_lock: boolean;
  level_name?: string | null;
  game_type?: number | null;
  hardcore?: boolean;
  allow_commands?: boolean;
  seed?: string | null;
  version_name?: string | null;
  icon_data_url?: string | null;
}

export type LocalResourceKind = "mods" | "resource_packs" | "shader_packs";

export interface ImportLocalContentResult {
  imported: string[];
  replaced: string[];
  skipped: string[];
  mutation_rev: number;
}

export interface ExternalMcVersion {
  version_id: string;
  version_dir?: string;
  mc_version: string;
  loader: LoaderKind;
  loader_version: string;
  isolated: boolean;
  mods_count: number;
  saves_count: number;
  has_config: boolean;
  has_resourcepacks: boolean;
  has_shaderpacks: boolean;
}

export interface ExternalMcScanResult {
  mc_dir: string;
  versions: ExternalMcVersion[];
}

export interface ExternalMcImportResult {
  instance_id: string;
  name: string;
  mc_version: string;
  loader: LoaderKind;
  loader_version: string;
  copied_files: number;
  downloaded_core_files: number;
}

export type ModpackExportFormat = "mrpack" | "zip";

export interface ExportModpackReport {
  instance_id: string;
  output_path: string;
  format: ModpackExportFormat;
  file_count: number;
  total_bytes: number;
}

export type * from "./inspectionTypes";

export interface VerifyInstanceResult {
  instance_id: string;
  verified_ok: boolean;
  repaired_files: number;
  repaired_bytes: number;
  required_java_major: number;
}

export interface CreateShortcutResult {
  instance_id: string;
  shortcut_path: string;
  platform: string;
}

export interface AppUpdateCheckResult {
  current_version: string;
  latest_version: string;
  update_available: boolean;
  published_at?: string | null;
  changelog?: string | null;
  download_url?: string | null;
  sha256?: string | null;
  release_page_url?: string | null;
  deferred_by_running_game: boolean;
  source: string;
}

export type {
  AiStreamDeltaEvent, AppCapabilitiesEvent, DesktopAiFeedbackEvent, DesktopL3ApprovalEvent,
  CloseGuardRequest, DmcEventEnvelope, DmcEventTopic, FeedbackDecision, LaunchStage, L3Decision, McLaunchStageEvent, McLogBatch,
  McProcessStateEvent, PendingApprovalsSnapshot, RunState, TaskProgressBatch, TaskProgressItem, TurnSnapshotRef,
} from "./eventTypes";
export type { ActiveRunRecord, ActiveTasksSnapshot } from "./eventTypes";
