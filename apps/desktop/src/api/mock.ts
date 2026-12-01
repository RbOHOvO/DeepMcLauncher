//! 分发浏览器预览命令，协调取消、审批及进度事件。
import { capabilities, config, updateConfig } from "./mockConfig";
import { safeMarketDownloadUrl } from "./marketDownloadUrl";
import {
  importPreviewLocalFiles, importPreviewModpackArchive, mockInstances, previewCoreCall,
  previewError as error, previewInstance as instanceById, trashBytes,
} from "./mockData";
import { installJava, javaPlan } from "@/pages/downloads/previewJava";
import { mockJava, parseSkin, previewCheckUpdate, skinPresets } from "./mockExtras";
import type {
  AccountKind, AccountRecord, DesktopL3ApprovalEvent, DiskSpace,
  DmcEventEnvelope, FeedbackDecision, ImportLocalContentResult, InstanceSubdirKind, L3Decision,
  LaunchHandle, LocalResourceKind, PendingApprovalsSnapshot, TaskProgressItem,
} from "./types";

export { mockInspectDroppedModpack, mockListScreenshots, mockReadScreenshot } from "./mockExtras";

type Params = Record<string, unknown>;
type EventHandler = (event: DmcEventEnvelope) => void;
const listeners = new Set<EventHandler>();
const l3 = new Map<string, { event: DesktopL3ApprovalEvent; deadline: number; finish?: (decision: L3Decision) => void }>();
const feedback = new Map<string, PendingApprovalsSnapshot["ai_feedback"][number]>();
let finishFeedback: ((id: string, decision: FeedbackDecision, items?: string[]) => void) | undefined;
const deviceHandles = new Map<string, number>();
const runs = new Map<string, LaunchHandle>([["02", 41_208], ["04", 43_916]].map(([id, pid]) => [
  `preview-run-${id}`,
  { run_id: `preview-run-${id}`, instance_id: String(id), pid: Number(pid), log_file: "<DataRoot>/logs/latest.log", started_at: 0 },
]));
const startingRuns = new Set<string>();
const activeTasks = new Map<string, TaskProgressItem>();

function emit(event: DmcEventEnvelope) {
  for (const listener of listeners) listener(structuredClone(event));
}

export function publishMockEvent(event: DmcEventEnvelope) {
  if (event.topic === "desktop.l3_approval_requested" && !l3.has(event.payload.request_id)) {
    const seconds = Math.min(60, Math.max(0, event.payload.fixed_timeout_secs));
    l3.set(event.payload.request_id, { event: event.payload, deadline: performance.now() + seconds * 1000 });
  }
  if (event.topic === "ai.feedback_requested") feedback.set(event.payload.request_id, event.payload);
  emit(event);
}

export function subscribeMockEvents(listener: EventHandler) {
  listeners.add(listener);
  return () => { listeners.delete(listener); };
}

export function mockPendingApprovals(): PendingApprovalsSnapshot {
  const now = performance.now();
  return structuredClone({
    l3: [...l3.values()].filter(({ deadline }) => deadline > now).map(({ event, deadline }) => ({
      ...event, fixed_timeout_secs: Math.ceil((deadline - now) / 1000),
    })),
    ai_feedback: [...feedback.values()],
  });
}

export function resolveMockL3(requestId: string, decision: L3Decision): boolean {
  const request = l3.get(requestId);
  if (!request) return false;
  l3.delete(requestId);
  const expired = performance.now() >= request.deadline;
  request.finish?.(expired ? "Timeout" : decision);
  return !expired || decision === "Timeout";
}

export function resolveMockFeedback(requestId: string, decision: FeedbackDecision, items?: string[]): boolean {
  const payload = feedback.get(requestId)?.card;
  if (payload?.kind === "trial_observation" && decision === "approved"
    && (items?.length !== 1 || !payload.card.choices.some((choice) => choice === items[0]))) return false;
  const found = feedback.delete(requestId);
  if (found) finishFeedback?.(requestId, decision, items);
  return found;
}

export async function mockReadArtifact(sessionId: string, artifactId: string, offset: number, limit: number) {
  const { readPreviewArtifact } = await import("@/pages/assistant/previewAssistant");
  return readPreviewArtifact(sessionId, artifactId, offset, limit);
}

function askApproval(command: string, target_summary: string, risk_summary: string): Promise<void> {
  const request_id = crypto.randomUUID();
  const event: DesktopL3ApprovalEvent = {
    request_id, channel: "desktop_ui", command, target_summary, risk_summary, fixed_timeout_secs: 60,
  };
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => resolveMockL3(request_id, "Timeout"), 60_000);
    l3.set(request_id, {
      event,
      deadline: performance.now() + 60_000,
      finish(decision) {
        clearTimeout(timer);
        if (decision === "Approved") resolve();
        else if (decision === "Timeout") reject(error("APPROVAL_TIMEOUT", "审批已超时。"));
        else reject(error("APPROVAL_DENIED", "已取消操作。"));
      },
    });
    emit({ topic: "desktop.l3_approval_requested", payload: event });
  });
}

function assertWritable(id: string) {
  if ([...runs.values()].some(({ instance_id }) => instance_id === id)) {
    throw error("INSTANCE_BUSY", "版本正在运行。");
  }
}

function createAccount(kind: AccountKind, params: Params): AccountRecord {
  const username = kind === "microsoft" ? "MicrosoftPlayer" : String(params.username ?? "").trim();
  if (!username) throw error("INVALID_PARAMS", "请输入玩家名称。");
  const uuid = crypto.randomUUID();
  const skinRaw = typeof params.skin_url === "string" ? params.skin_url.trim() : "";
  const skin_url = skinRaw && (/^data:image\/png;base64,[A-Za-z0-9+/=]+$/.test(skinRaw) || /^https:\/\//i.test(skinRaw))
    ? skinRaw : undefined;
  const account: AccountRecord = {
    id: uuid, uuid: typeof params.custom_uuid === "string" ? params.custom_uuid : uuid,
    kind, username, ...(skin_url ? { skin_url } : {}), updated_at: new Date().toISOString(),
  };
  config.accounts.push(account);
  if (params.set_as_default === true || !config.default_account_id) config.default_account_id = account.id;
  return account;
}

function diskSpace(): DiskSpace {
  return {
    disks: [{ name: "预览磁盘", mount_point: "/preview", available_bytes: 96 * 2 ** 30, total_bytes: 256 * 2 ** 30 }],
    app_dir: "<AppDir>", data_root: config.data_root ?? "<DataRoot>", trash_bytes: trashBytes(),
  };
}

export function mockOpenInstanceSubdir(instanceId: string, kind: InstanceSubdirKind): string {
  instanceById(instanceId);
  const suffix = { root: "", crash_reports: "crash-reports", resource_packs: "resourcepacks", shader_packs: "shaderpacks" };
  const dir = kind in suffix ? suffix[kind as keyof typeof suffix] : kind;
  return ["<DataRoot>", "instances", instanceId, dir].filter(Boolean).join("/");
}

const installingMockIds = new Set<string>();
const cancellableMockCalls = new Map<string, { cancelled: boolean }>();

export function cancelMockCall(callId: string): boolean {
  const entry = cancellableMockCalls.get(callId);
  if (!entry || entry.cancelled) return false;
  entry.cancelled = true;
  cancellableMockCalls.delete(callId);
  return true;
}

function mockLaunch(params: Params): LaunchHandle {
  const instance = instanceById(params.instance_id);
  if (installingMockIds.has(instance.id)) throw error("INSTANCE_BUSY", "该版本正在安装中，请等待安装完成后再启动。");
  const singleWorld = typeof params.quick_play_singleplayer === "string" ? params.quick_play_singleplayer.trim() : "";
  const run_id = crypto.randomUUID();
  const run = {
    run_id, instance_id: instance.id, pid: 41_200 + runs.size,
    log_file: "<DataRoot>/logs/latest.log", started_at: Math.floor(Date.now() / 1000),
  };
  runs.set(run_id, run);
  startingRuns.add(run_id);
  emit({ topic: "mc.process_state", payload: { run_id, instance_id: instance.id, state: "STARTING" } });
  setTimeout(() => {
    if (!runs.has(run_id)) return;
    startingRuns.delete(run_id);
    emit({ topic: "mc.process_state", payload: { run_id, instance_id: instance.id, state: "RUNNING" } });
    const lines = singleWorld
      ? [`[INFO] 正在通过 --quickPlaySingleplayer 直入单人世界「${singleWorld}」…`, "[INFO] 预览运行已就绪。"]
      : ["[INFO] 预览运行已就绪。"];
    emit({ topic: "mc.log_batch", payload: { run_id, seq: 1, dropped_frames: 0, lines } });
  }, 250);
  return run;
}

async function progress(label: string, total_files: number, instance_id?: string, call_id?: string) {
  const task_id = crypto.randomUUID();
  const total_bytes = total_files * 2 ** 20;
  const token = call_id ? { cancelled: false } : null;
  if (call_id && token) cancellableMockCalls.set(call_id, token);
  if (instance_id) installingMockIds.add(instance_id);
  const sendFrame = (ratio: number, status: string, speed: number) => {
    const task: TaskProgressItem = {
      task_id, label, instance_id, call_id, status, total_files, total_bytes,
      completed_bytes: Math.round(total_bytes * ratio), speed_bytes_per_sec: speed,
      completed_files: Math.round(total_files * ratio),
    };
    if (status === "running") activeTasks.set(task_id, task);
    else activeTasks.delete(task_id);
    emit({ topic: "task.progress_batch", payload: { dropped_frames: 0, tasks: [task] } });
  };
  try {
    for (const ratio of [0.1, 0.5, 0.85, 1]) {
      if (token?.cancelled) { sendFrame(ratio, "cancelled", 0); throw error("CANCELLED", "操作已取消。"); }
      sendFrame(ratio, ratio === 1 ? "completed" : "running", 6 * 2 ** 20);
      if (ratio < 1) await new Promise<void>((resolve) => setTimeout(resolve, 180));
    }
    return { downloaded_files: total_files, downloaded_bytes: total_bytes };
  } finally {
    if (call_id) cancellableMockCalls.delete(call_id);
    if (instance_id) installingMockIds.delete(instance_id);
  }
}

async function dispatch(command: string, params: Params, callId?: string): Promise<unknown> {
  if (["ai.presets_list", "ai.presets_upsert", "ai.presets_delete"].includes(command)) {
    const { previewPresetCall } = await import("@/pages/assistant/previewPresets");
    return previewPresetCall(command, params);
  }
  if (command.startsWith("ai.") || command === "artifact.read") {
    if (command === "ai.memory_set" && params.scope === "instance" && typeof params.instance_id === "string") {
      assertWritable(params.instance_id.trim());
    }
    const { previewAiCall, resolvePreviewFeedback } = await import("@/pages/assistant/previewAssistant");
    finishFeedback = resolvePreviewFeedback;
    return await previewAiCall(command, params, config.ai_enabled, {
      publish: publishMockEvent, clear: (requestId) => { feedback.delete(requestId); },
    });
  }
  switch (command) {
    case "app.status": return capabilities();
    case "app.check_update": {
      const rawFeed = typeof params.feed_url === "string" ? params.feed_url.trim() : "";
      return previewCheckUpdate(rawFeed || config.update_feed_url, runs.size > 0);
    }
    case "config.get": return config;
    case "config.schema": return { type: "object", title: "AppConfig" };
    case "config.update": {
      const updated = await updateConfig(params, askApproval);
      emit({ topic: "app.capabilities", payload: capabilities() });
      return updated;
    }
    case "config.set_mirror_enabled": {
      const id = params.mirror_id;
      if (id !== "bmclapi" && id !== "mojang") throw error("NOT_FOUND", "下载源不存在。");
      const enabled = params.enabled === true;
      config.mirrors[id].enabled = enabled;
      emit({ topic: "app.capabilities", payload: capabilities() });
      return { mirror_id: id, enabled, mirrors: config.mirrors };
    }
    case "config.set_proxy_credentials": return { cred_key: String(params.cred_key) };
    case "auth.list": {
      const custom_client_id = config.ms_client_id ?? null;
      return {
        accounts: config.accounts, default_account_id: config.default_account_id ?? null,
        microsoft_auth: custom_client_id
          ? { configured: true, source: "config", custom_client_id }
          : { configured: true, source: "builtin", custom_client_id: null },
      };
    }
    case "auth.prepare_yggdrasil_injector":
      return { path: "preview/pool/tools/authlib-injector.jar", version: "preview", sha256: "0".repeat(64), already_present: true };
    case "auth.create_offline": return createAccount("offline", params);
    case "auth.login_microsoft_browser": return createAccount("microsoft", params);
    case "auth.login_yggdrasil": {
      const { api_url } = parseSkin({ url: params.server_url ?? params.api_url });
      const account = createAccount("yggdrasil", params);
      account.yggdrasil_api_url = api_url;
      return account;
    }
    case "auth.yggdrasil_presets": return skinPresets;
    case "auth.parse_yggdrasil_shortcut": return parseSkin(params);
    case "auth.start_microsoft_device": {
      const device_handle_id = crypto.randomUUID();
      const expires_in_secs = 900;
      deviceHandles.set(device_handle_id, Date.now() + expires_in_secs * 1000);
      return { device_handle_id, user_code: "DEMO7421", verification_uri: "https://microsoft.com/devicelogin",
        expires_in_secs, interval_secs: 5, message: "浏览器预览设备码" };
    }
    case "auth.poll_microsoft_device": {
      const id = String(params.device_handle_id);
      const deadline = deviceHandles.get(id);
      deviceHandles.delete(id);
      if (!deadline || Date.now() >= deadline) throw error("NOT_FOUND", "设备码已过期，请重新获取。");
      await new Promise<void>((resolve) => setTimeout(resolve, 600));
      return createAccount("microsoft", params);
    }
    case "auth.remove":
    case "auth.set_default": {
      const account = config.accounts.find(({ id }) => id === params.account_id);
      if (!account) throw error("NOT_FOUND", "指定账号不存在。");
      if (command === "auth.set_default") {
        config.default_account_id = account.id;
        return null;
      }
      config.accounts.splice(config.accounts.indexOf(account), 1);
      if (config.default_account_id === account.id) config.default_account_id = config.accounts[0]?.id;
      return { removed_account: account, default_account_id: config.default_account_id ?? null };
    }
    case "instance.list": return mockInstances;
    case "instance.get": return instanceById(params.instance_id ?? params.id);
    case "java.list":
    case "java.scan": return mockJava;
    case "java.match": return javaPlan(params.mc_version);
    case "java.install": return installJava(params);
    case "system.disk_space": return diskSpace();
    case "system.open_url": {
      const url = safeMarketDownloadUrl(params.url);
      if (!url) throw error("INVALID_PARAMS", "下载页须使用不含凭据的 HTTPS 地址。");
      window.open(url, "_blank", "noopener,noreferrer");
      return { opened: true, url };
    }
    case "mc.preflight": {
      const { previewPreflight } = await import("./mockPreflight");
      return previewPreflight(params, runs);
    }
    case "mc.launch": return mockLaunch(params);
    case "mc.list_active_runs": return [...runs.values()].map(({ run_id, instance_id, pid, started_at }) => ({
      run_id, instance_id, pid, started_at, is_clone: false, stopped_by_user: false, updated_at: started_at,
      state: startingRuns.has(run_id) ? "STARTING" : "RUNNING",
    }));
    case "tasks.list_active": return { tasks: [...activeTasks.values()], installing_instances: [...installingMockIds] };
    case "mc.subdir": return mockOpenInstanceSubdir(String(params.instance_id), params.kind as InstanceSubdirKind);
    case "mc.stop": {
      const run_id = String(params.run_id);
      const run = runs.get(run_id);
      if (!run) throw error("PROCESS_NOT_FOUND", "运行任务已退出。");
      runs.delete(run_id);
      const stop_reason = startingRuns.delete(run_id) ? "cancelled_before_spawn" : "user_stop";
      emit({ topic: "mc.process_state", payload: { run_id, instance_id: run.instance_id, state: "EXITED", stop_reason } });
      return null;
    }
    default: return await previewCoreCall(command, params, {
      approve: askApproval,
      progress: (label, files, instanceId) => progress(label, files, instanceId, callId),
      writable: assertWritable,
    });
  }
}

export async function mockCall(command: string, params: Params, callId?: string): Promise<unknown> {
  const result = await dispatch(command, params, callId);
  if ((command === "mod.install" || command === "content.install") && result && typeof result === "object") {
    // 预览也保留事务详情，调用方可同时读取安装标志与 mutation_rev 等旧字段。
    return structuredClone({ installed: true, requires_manual_download: false, ...result });
  }
  return structuredClone(result);
}

export async function mockImportDroppedFiles(
  instanceId: string, kind: LocalResourceKind, paths: string[],
): Promise<ImportLocalContentResult> {
  return structuredClone(importPreviewLocalFiles(instanceId, kind, paths, assertWritable));
}

export async function mockImportDroppedModpack(path: string, customName?: string, callId?: string) {
  return importPreviewModpackArchive(path, customName, (label, files) => progress(label, files, undefined, callId));
}
