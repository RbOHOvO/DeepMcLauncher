/** 统一接入 Tauri 命令、调用取消、审批专用入口与浏览器预览传输。 */
import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import type {
  CallResponse, DmcError, DmcEventEnvelope, FeedbackDecision, InstanceSubdirKind,
  L3Decision, PendingApprovalsSnapshot,
} from "./types";

export const TAURI_EVENT_NAME = "dmc:event";
type Params = Record<string, unknown>;
const activeCallsByCommand = new Map<string, Set<string>>();
let mockModulePromise: Promise<typeof import("./mock")> | null = null;
function loadMock() {
  return (mockModulePromise ??= import("./mock"));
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
  return () => {
    const current = activeCallsByCommand.get(command);
    if (!current) return;
    current.delete(callId);
    if (!current.size) activeCallsByCommand.delete(command);
  };
}

async function call<T>(
  command: string, params: Params, confirmToken?: string, sessionId?: string, callId?: string,
): Promise<T> {
  const untrack = trackCall(command, callId);
  try {
    if (!isTauriRuntime()) {
      const { mockCall } = await loadMock();
      return await mockCall(command, params) as T;
    }
    const args = { command, params, confirmToken: confirmToken ?? null };
    return unwrap(await (sessionId === undefined
      ? invokeNative<CallResponse<T>>("dmc_call", { ...args, callId: callId ?? null })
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

export function dmcCallSession<T = unknown>(
  command: string, sessionId: string, params: Params = {}, confirmToken?: string,
): Promise<T> {
  return call<T>(command, params, confirmToken, sessionId);
}

export async function cancelDmcCall(callId: string): Promise<boolean> {
  if (!callId.trim()) return false;
  if (!isTauriRuntime()) return false;
  return invokeNative<boolean>("dmc_cancel_call", { callId });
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

function isAllowedExternalUrl(raw: string): boolean {
  try {
    const parsed = new URL(raw.trim());
    if (parsed.protocol !== "https:" || parsed.username || parsed.password) return false;
    const host = parsed.hostname.toLowerCase();
    if (host === "www.mcmod.cn" || host === "modrinth.com") return parsed.pathname.length > 1;
    if (host === "www.microsoft.com") return parsed.pathname === "/link" || parsed.pathname.startsWith("/link/");
    if (host === "microsoft.com") return parsed.pathname === "/devicelogin" || parsed.pathname.startsWith("/devicelogin/");
    if (host === "login.live.com") return parsed.pathname.startsWith("/oauth20_remoteconnect.srf");
    return false;
  } catch { return false; }
}

export async function openExternalUrl(url: string): Promise<void> {
  const target = url.trim();
  if (!isAllowedExternalUrl(target)) return;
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
      return await (await loadMock()).mockImportDroppedModpack(path, name) as T;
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

export async function subscribeDmcEvents(handler: (envelope: DmcEventEnvelope) => void): Promise<UnlistenFn> {
  if (!isTauriRuntime()) return (await loadMock()).subscribeMockEvents(handler);
  return listen<DmcEventEnvelope>(TAURI_EVENT_NAME, (event) => handler(event.payload));
}
