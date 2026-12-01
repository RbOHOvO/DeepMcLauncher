//! 统一接入 Tauri 命令、调用取消、审批专用入口与浏览器预览传输。
import { useSyncExternalStore } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import type {
  AppConfig, CallResponse, DesktopCloseAction, DmcError, DmcEventEnvelope, FeedbackDecision, ImportLocalContentResult,
  InstanceSubdirKind, L3Decision, LocalResourceKind, PendingApprovalsSnapshot, PickedPathResult, PickPathKind,
} from "./types";

import type { PresetList, PresetUpsert } from "@/pages/assistant/sessionTypes";
import type { PreflightParams, PreflightReport } from "@/pages/versions/preflightTypes";

export const TAURI_EVENT_NAME = "dmc:event";
type Params = Record<string, unknown>;
const activeCallsByCommand = new Map<string, Set<string>>();
let activeCallIdsSnapshot: ReadonlySet<string> = new Set();
const callIdListeners = new Set<() => void>();
const AUTO_CALL_ID_COMMANDS = new Set([
  "mc.install_instance",
  "mc.change_loader",
  "mc.verify_instance",
  "instance.import",
  "instance.import_external_mc",
  "instance.export",
  "content.install",
  "mod.install",
  "mod.batch_update",
  "mod.install_missing_deps",
  "java.install",
  "mc.launch",
]);
let mockModulePromise: Promise<typeof import("./mock")> | null = null;
function loadMock() {
  return (mockModulePromise ??= import("./mock"));
}

function publishCallIds(next: Set<string>) {
  activeCallIdsSnapshot = next;
  for (const listener of callIdListeners) listener();
}

export function useWindowCallIds(): ReadonlySet<string> {
  return useSyncExternalStore(
    (listener) => {
      callIdListeners.add(listener);
      return () => { callIdListeners.delete(listener); };
    },
    () => activeCallIdsSnapshot,
  );
}

export function isTauriRuntime(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

function hasDmcError(error: unknown): error is DmcError {
  return typeof error === "object" && error !== null
    && "code" in error && typeof error.code === "string"
    && "message" in error && typeof error.message === "string"
    && "retryable" in error && typeof error.retryable === "boolean"
    && (!("hint" in error) || typeof error.hint === "string");
}

export function toDmcError(error: unknown): DmcError {
  if (hasDmcError(error)) return error;
  if (typeof error === "string" && error.trim()) {
    return { code: "INTERNAL_ERROR", message: error.trim(), retryable: false };
  }
  if (error instanceof Error && error.message.trim()) {
    return { code: "INTERNAL_ERROR", message: error.message.trim(), retryable: false };
  }
  return { code: "INTERNAL_ERROR", message: "桌面服务调用失败。", retryable: false };
}

async function invokeNative<T>(command: string, args?: Params): Promise<T> {
  try {
    return await invoke<T>(command, args);
  } catch (error) {
    throw toDmcError(error);
  }
}

function unwrap<T>(response: CallResponse<T>): T {
  if (response.error || !response.ok || response.result === undefined) {
    throw response.error ?? toDmcError(undefined);
  }
  return response.result;
}

function trackCall(command: string, callId?: string): () => void {
  if (!callId) return () => {};
  let bucket = activeCallsByCommand.get(command);
  if (!bucket) {
    bucket = new Set();
    activeCallsByCommand.set(command, bucket);
  }
  bucket.add(callId);
  if (!activeCallIdsSnapshot.has(callId)) {
    const next = new Set(activeCallIdsSnapshot);
    next.add(callId);
    publishCallIds(next);
  }
  return () => {
    const current = activeCallsByCommand.get(command);
    if (current) {
      current.delete(callId);
      if (!current.size) activeCallsByCommand.delete(command);
    }
    if (activeCallIdsSnapshot.has(callId)) {
      const next = new Set(activeCallIdsSnapshot);
      next.delete(callId);
      publishCallIds(next);
    }
  };
}

async function call<T>(
  command: string, params: Params, confirmToken?: string, sessionId?: string, callId?: string,
): Promise<T> {
  const effectiveCallId = callId ?? (
    sessionId === undefined && AUTO_CALL_ID_COMMANDS.has(command)
      ? `${command}_${crypto.randomUUID()}`
      : undefined
  );
  const untrack = trackCall(command, effectiveCallId);
  try {
    if (!isTauriRuntime()) {
      const { mockCall } = await loadMock();
      return await mockCall(command, params, effectiveCallId) as T;
    }
    const args = { command, params, confirmToken: confirmToken ?? null };
    return unwrap(await (sessionId === undefined
      ? invokeNative<CallResponse<T>>("dmc_call", { ...args, callId: effectiveCallId ?? null })
      : invokeNative<CallResponse<T>>("dmc_call_session", { ...args, sessionId })));
  } finally {
    untrack();
  }
}

export function dmcCall<T = unknown>(
  command: string, params: Params = {}, confirmToken?: string, callId?: string,
): Promise<T> {
  return call<T>(command, params, confirmToken, undefined, callId);
}

export const mcHarness = {
  preflight: (params: PreflightParams) => dmcCall<PreflightReport>("mc.preflight", params),
  listPresets: () => dmcCall<PresetList>("ai.presets_list"),
  upsertPreset: (params: PresetUpsert) => dmcCall<PresetList>("ai.presets_upsert", params),
  deletePreset: (params: { expected_revision: number; id: string }) => dmcCall<PresetList>("ai.presets_delete", params),
};

export function dmcCallSession<T = unknown>(
  command: string, sessionId: string, params: Params = {}, confirmToken?: string,
): Promise<T> {
  return call<T>(command, params, confirmToken, sessionId);
}

export async function pickHostPath(kind: PickPathKind, defaultName?: string): Promise<PickedPathResult | null> {
  if (!isTauriRuntime()) return null;
  return invokeNative("dmc_pick_path", { kind, defaultName });
}

export async function applyPickedDataRoot(ticketId: string): Promise<AppConfig> {
  if (!isTauriRuntime()) {
    throw { code: "SANDBOX_VIOLATION", message: "目录选择凭据仅在桌面端有效。", retryable: false } satisfies DmcError;
  }
  return unwrap(await invokeNative<CallResponse<AppConfig>>("dmc_apply_picked_data_root", { ticketId }));
}

export async function confirmDesktopClose(action: DesktopCloseAction): Promise<void> {
  if (isTauriRuntime()) await invokeNative<void>("dmc_confirm_close", { action });
}

export async function cancelDmcCall(callId: string): Promise<boolean> {
  const trimmed = callId.trim();
  if (!trimmed) return false;
  if (!isTauriRuntime()) {
    return (await loadMock()).cancelMockCall(trimmed);
  }
  return invokeNative<boolean>("dmc_cancel_call", { callId: trimmed });
}

export async function cancelCommandCalls(command: string): Promise<boolean> {
  const ids = [...(activeCallsByCommand.get(command) ?? [])];
  if (!ids.length) return false;
  const results = await Promise.all(ids.map((id) => cancelDmcCall(id).catch(() => false)));
  return results.some(Boolean);
}

export async function resolveL3Approval(requestId: string, decision: L3Decision): Promise<boolean> {
  if (isTauriRuntime()) return invokeNative("dmc_resolve_l3_approval", { requestId, decision });
  return (await import("./mock")).resolveMockL3(requestId, decision);
}

export async function resolveAiFeedback(
  requestId: string, decision: FeedbackDecision, selectedItems?: string[],
): Promise<boolean> {
  if (isTauriRuntime()) {
    return invokeNative("dmc_resolve_ai_feedback", { requestId, decision, selectedItems: selectedItems ?? null });
  }
  return (await import("./mock")).resolveMockFeedback(requestId, decision, selectedItems);
}

export async function fetchPendingApprovals(): Promise<PendingApprovalsSnapshot> {
  if (isTauriRuntime()) return invokeNative("dmc_pending_approvals");
  return (await import("./mock")).mockPendingApprovals();
}

export async function openInstanceSubdir(instanceId: string, kind: InstanceSubdirKind): Promise<string> {
  if (isTauriRuntime()) return invokeNative("dmc_open_instance_subdir", { instanceId, kind });
  return (await import("./mock")).mockOpenInstanceSubdir(instanceId, kind);
}

export interface ScreenshotEntry {
  file_name: string;
  rel_path: string;
  size_bytes: number;
  modified_at: number | null;
}

export async function listScreenshots(instanceId: string): Promise<ScreenshotEntry[]> {
  if (isTauriRuntime()) return invokeNative("dmc_list_screenshots", { instanceId });
  return (await import("./mock")).mockListScreenshots(instanceId);
}

export async function readScreenshotDataUrl(instanceId: string, fileName: string): Promise<string> {
  if (isTauriRuntime()) return invokeNative("dmc_read_screenshot", { instanceId, fileName });
  return (await import("./mock")).mockReadScreenshot(instanceId, fileName);
}

function isAllowedExternalUrl(raw: string, allowOrigin?: string): boolean {
  try {
    // URL 会在解析时折叠点段，先检查输入路径；查询参数里的编码不参与路径校验。
    const pathAndAuthority = raw.split(/[?#]/, 1)[0];
    const unsafeSegment = pathAndAuthority.split("/").some(
      (part) => part === "." || part === ".." || /%(?:2e|2f|5c|00)/i.test(part),
    );
    if (!/^https:\/\//i.test(raw) || /[\s\p{Cc}\\]/u.test(raw) || unsafeSegment) return false;
    if (new TextEncoder().encode(raw).length > 512) return false;
    const parsed = new URL(raw);
    if (parsed.protocol !== "https:" || parsed.username || parsed.password) return false;
    if (allowOrigin) {
      try {
        const expected = new URL(allowOrigin);
        if (!expected.username && !expected.password && parsed.origin === expected.origin) return true;
      } catch { /* 忽略无效自定义源。 */ }
    }
    if (parsed.port) return false;
    const host = parsed.hostname;
    const segments = parsed.pathname.split("/").filter(Boolean);
    if (host === "www.mcmod.cn" || host === "modrinth.com" || host === "www.curseforge.com") {
      return segments.length > 0;
    }
    if (host === "github.com") return segments[0] === "MyNameIsZRN" && segments[1] === "DeepMcLauncher";
    if (segments.length !== 1) return false;
    if (host === "www.microsoft.com") return segments[0] === "link";
    if (host === "microsoft.com") return segments[0] === "devicelogin";
    if (host === "login.live.com") return segments[0] === "oauth20_remoteconnect.srf";
    return false;
  } catch { return false; }
}

export async function openExternalUrl(url: string, options?: { allowOrigin?: string }): Promise<void> {
  const target = url.trim();
  if (!isAllowedExternalUrl(target, options?.allowOrigin)) {
    throw {
      code: "SANDBOX_VIOLATION",
      message: "该外部链接不在受信任域名白名单内。",
      retryable: false,
    } satisfies DmcError;
  }
  if (isTauriRuntime()) {
    await invokeNative<void>("dmc_open_external_url", { url: target });
    return;
  }
  window.open(target, "_blank", "noopener,noreferrer");
}

export interface ModpackPreview {
  format: "modrinth" | "curseforge" | "mcbbs" | "multimc";
  name: string;
  version?: string;
  summary?: string;
  author?: string;
  mc_version: string;
  loader: "vanilla" | "fabric" | "neoforge" | "forge" | "quilt";
  loader_version: string;
  remote_file_count: number;
  override_file_count: number;
  skipped_curseforge_files: number;
}

export async function inspectDroppedModpack(path: string): Promise<ModpackPreview> {
  if (isTauriRuntime()) return invokeNative<ModpackPreview>("dmc_inspect_dropped_modpack", { path });
  return (await loadMock()).mockInspectDroppedModpack(path);
}

export async function importDroppedModpack<T = unknown>(
  path: string,
  name?: string,
  callId?: string,
): Promise<T> {
  const untrack = trackCall("instance.import", callId);
  try {
    if (!isTauriRuntime()) {
      return await (await loadMock()).mockImportDroppedModpack(path, name, callId) as T;
    }
    return unwrap(await invokeNative<CallResponse<T>>("dmc_import_dropped_modpack", {
      path,
      name: name ?? null,
      callId: callId ?? null,
    }));
  } finally {
    untrack();
  }
}

export async function importDroppedFiles(
  instanceId: string,
  kind: LocalResourceKind,
  paths: string[],
): Promise<ImportLocalContentResult> {
  if (!isTauriRuntime()) {
    return (await loadMock()).mockImportDroppedFiles(instanceId, kind, paths);
  }
  return unwrap(await invokeNative<CallResponse<ImportLocalContentResult>>("dmc_import_dropped_files", {
    instanceId,
    kind,
    paths,
  }));
}

export async function subscribeDmcEvents(handler: (envelope: DmcEventEnvelope) => void): Promise<UnlistenFn> {
  if (!isTauriRuntime()) return (await loadMock()).subscribeMockEvents(handler);
  return listen<DmcEventEnvelope>(TAURI_EVENT_NAME, (event) => handler(event.payload));
}
