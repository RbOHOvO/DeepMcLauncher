/** 封装助手会话管理、压缩与工作区文件列表桌面命令。 */
import { dmcCall } from "@/api/dmc";
import type {
  CompactResult, DiaryEvent, MemoryReceipt, MemorySnapshot, SessionFork, SessionLabel, SessionOpen, SessionScope,
  SessionSearchHit, SessionSummary,
} from "./sessionTypes";
import { sessionKey } from "./sessionTypes";

const LABELS_KEY = "dmc.assistant.session-labels.v1";

export function readLabels(): Record<string, SessionLabel> {
  try {
    const raw: unknown = JSON.parse(localStorage.getItem(LABELS_KEY) ?? "{}");
    if (typeof raw !== "object" || raw === null) return {};
    return Object.fromEntries(Object.entries(raw).flatMap(([key, entry]: [string, unknown]) => {
      if (typeof entry !== "object" || entry === null) return [];
      const label: SessionLabel = {
        title: "title" in entry && typeof entry.title === "string" && entry.title.trim() ? entry.title.trim() : undefined,
        pinned: "pinned" in entry && entry.pinned === true,
        archived: "archived" in entry && entry.archived === true,
      };
      return [[key, label]];
    }));
  } catch {
    return {};
  }
}

export function writeLabels(labels: Record<string, SessionLabel>) {
  try { localStorage.setItem(LABELS_KEY, JSON.stringify(labels)); } catch { /* 当前页面仍保留标签 */ }
}

export function summaryKey(summary: SessionSummary) {
  return sessionKey(summary.scope, summary.session_id);
}

export function sessionTitle(summary: SessionSummary, label?: SessionLabel, liveInput?: string) {
  if (label?.title?.trim()) return label.title.trim();
  const raw = summary.last_user_preview?.trim() || liveInput?.trim() || "";
  return raw.replace(/\s+/g, " ") || "新会话";
}

export function openSession(scope: SessionScope, session_id: string) {
  return dmcCall<SessionOpen>("ai.session_open", { scope, session_id, create_if_missing: false });
}

export function createSession(scope: SessionScope) {
  return dmcCall<SessionOpen>("ai.session_open", { scope, create_if_missing: true });
}

export async function listSessions(scope: SessionScope) {
  const result = await dmcCall<{ sessions: SessionSummary[] }>("ai.session_list", { scope });
  return result.sessions;
}

export function forkSession(scope: SessionScope, source_session_id: string, from_seq: number) {
  return dmcCall<SessionFork>("ai.session_fork", { scope, source_session_id, from_seq });
}

export function deleteSession(scope: SessionScope, session_id: string) {
  return dmcCall<{ session_id: string; deleted: boolean }>("ai.session_delete", { scope, session_id });
}

export function compactSession(session: SessionOpen, selectedProfile?: string, keep_recent_turns?: number) {
  // 分叉或退出时可能只写入了档案选择记录。与 Rust 一样，以配对的玩家输入确认该档案。
  let pending: Extract<DiaryEvent, { type: "turn_profile_selected" }> | undefined;
  let profileId = selectedProfile;
  for (const event of session.events) {
    if (event.type === "turn_profile_selected") pending = event;
    if (event.type === "user_input") {
      if (pending?.turn_id === event.turn_id) profileId = pending.profile_id;
      pending = undefined;
    }
  }
  return dmcCall<CompactResult>("ai.session_compact", {
    scope: session.scope,
    session_id: session.session_id,
    ...(profileId ? { profile_id: profileId } : {}),
    ...(keep_recent_turns !== undefined ? { keep_recent_turns } : {}),
  });
}

export async function listWorkspaceFiles(scope: SessionScope, query?: string) {
  const res = await dmcCall<{ files: string[] }>("ai.workspace_files", { scope, query, limit: 80 });
  return res.files;
}

export async function searchSessions(query: string, scope?: SessionScope, limit = 20) {
  const res = await dmcCall<{ query: string; hits: SessionSearchHit[] }>("ai.session_search", {
    query,
    ...(scope ? { scope } : {}),
    limit,
  });
  return res.hits;
}

const imageDataUrlCache = new Map<string, string>();

export async function readSessionImage(sessionId: string, attachmentId: string): Promise<string> {
  const cacheKey = `${sessionId}:${attachmentId}`;
  const cached = imageDataUrlCache.get(cacheKey);
  if (cached) return cached;
  const res = await dmcCall<{ mime_type: string; data_url: string }>("ai.read_image", {
    session_id: sessionId,
    attachment_id: attachmentId,
  });
  if (imageDataUrlCache.size > 120) {
    const oldest = imageDataUrlCache.keys().next().value;
    if (oldest) imageDataUrlCache.delete(oldest);
  }
  imageDataUrlCache.set(cacheKey, res.data_url);
  return res.data_url;
}

export function getMemory(instanceId?: string) {
  return dmcCall<MemorySnapshot>("ai.memory_get", instanceId ? { instance_id: instanceId } : {});
}

export function setMemory(scope: "global" | "instance", content: string, sha256: string | null, instanceId: string | null) {
  return dmcCall<MemoryReceipt>("ai.memory_set", {
    scope,
    content,
    ...(sha256 == null ? { expected_absent: true } : { expected_sha256: sha256 }),
    ...(scope === "instance" && instanceId ? { instance_id: instanceId } : {}),
  });
}
