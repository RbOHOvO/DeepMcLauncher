/** 在浏览器内演练助手会话、四类反馈、脱敏产物和撤回。 */
import { mockInstances, previewError } from "@/api/mockData";
import type { AiProfileSafeView, AiStreamDeltaEvent, DesktopAiFeedbackEvent, DmcEventEnvelope,
  FeedbackDecision, TurnSnapshotRef } from "@/api/types";
import type { ArtifactPage } from "./ArtifactReader";
import { sessionKey, type DiaryEvent, type SessionFork, type SessionOpen,
  type SessionScope, type SessionSummary, type TurnOutcome, type UndoResult, type Usage } from "./sessionTypes";

type Params = Record<string, unknown>;
type Card = DesktopAiFeedbackEvent["card"];
type CloneDiff = Extract<Card, { kind: "clone_diff" }>["card"];
type Result = { decision: FeedbackDecision; items?: string[] };
type Emission = Omit<Extract<AiStreamDeltaEvent, { kind: "text" | "reasoning" }>, "session_id" | "turn_id">
  | Omit<Extract<AiStreamDeltaEvent, { kind: "usage" }>, "session_id" | "turn_id">
  | Omit<Extract<AiStreamDeltaEvent, { kind: "tool_call" }>, "session_id" | "turn_id">
  | Omit<Extract<AiStreamDeltaEvent, { kind: "tool_result" }>, "session_id" | "turn_id">
  | Omit<Extract<AiStreamDeltaEvent, { kind: "turn_snapshot_ref" }>, "session_id" | "turn_id">;
interface PreviewEvents { publish: (event: DmcEventEnvelope) => void; clear: (requestId: string) => void }

const profiles = new Map<string, AiProfileSafeView>([["preview", {
  id: "preview", name: "本地预览模型", role: "primary", model_id: "preview", base_url: "http://localhost:11434/v1",
  reasoning_replay_policy: "auto", context_window: 65_536, is_active: true, has_api_key: false,
}]]);
const sessions = new Map<string, SessionOpen>();
const artifacts = new Map<string, string[]>();
const artifactKey = (sessionId: string, artifactId: string) => `${sessionId}:${artifactId}`;
const feedbackResolvers = new Map<string, (reply: Result) => void>();
const active = new Map<string, AbortController>();
const cloneReports = new Map<string, CloneDiff["report"]>();
const usage: Usage = { total_tokens: 782, prompt_tokens: 640, completion_tokens: 142, cached_tokens: null, prompt_cache_hit_tokens: 512 };
const now = () => Date.now();

function safeText(value: string) {
  return value.replace(/\bBearer\s+[^\s]+/gi, "<REDACTED:token>")
    .replace(/\b(?:sk|rk)-[\w-]{8,}\b/g, "<REDACTED:api_key>")
    .replace(/(\w+:\/\/)[^\s/]*@/g, "$1<REDACTED:proxy_auth>@")
    .replace(/(?:\/Users\/|\/home\/|[A-Za-z]:\\Users\\)[^/\\\s]+/g, "<USER_HOME>");
}

function scopeOf(p: Params): SessionScope {
  const scope = p.scope;
  if (typeof scope === "object" && scope !== null && "kind" in scope) {
    if (scope.kind === "global") return { kind: "global" };
    if (scope.kind === "instance" && "instance_id" in scope && typeof scope.instance_id === "string"
      && mockInstances.some((instance) => instance.id === scope.instance_id)) {
      return { kind: "instance", instance_id: scope.instance_id };
    }
  }
  throw previewError("INVALID_PARAMS", "请选择有效的会话项目。");
}

function open(scope: SessionScope, session_id: string) {
  const key = sessionKey(scope, session_id);
  let session = sessions.get(key);
  if (!session) {
    session = { session_id, scope, events: [{ type: "session_meta", session_id, scope, created_at: now(), forked_from: null }],
      latest_turn_snapshot_ref: null, can_undo: false };
    sessions.set(key, session);
  }
  return session;
}

const showcase = open({ kind: "instance", instance_id: "01" }, "ses_preview_check");
showcase.events.push(
  { type: "user_input", turn_id: "preview_initial", text: "启动前有哪些值得先检查的地方？", created_at: now(), attached_run_id: null },
  { type: "assistant_text", turn_id: "preview_initial", text: "先确认 Java 版本，再检查加载器和模组前置依赖。发送一条消息可演练流式诊断。", usage, created_at: now() },
);

function summary(session: SessionOpen): SessionSummary {
  const meta = session.events[0];
  const last = [...session.events].reverse().find((event) => event.type === "user_input");
  return { session_id: session.session_id, scope: session.scope, event_count: session.events.length,
    created_at: meta.type === "session_meta" ? meta.created_at : 0, modified_at: last?.created_at ?? now(),
    forked_from: meta.type === "session_meta" ? meta.forked_from : null, last_user_preview: last?.text.slice(0, 80) ?? null };
}

function diff(clone_id: string, paths?: unknown): CloneDiff {
  const report = cloneReports.get(clone_id);
  if (!report) throw previewError("NOT_FOUND", "预览副本已关闭。");
  const selected_paths = report.entries.map(({ rel_path }) => rel_path)
    .filter((path) => !Array.isArray(paths) || paths.includes(path));
  const partial = selected_paths.length < report.entries.length;
  return { report, selection: { selected_paths, verification_status: partial ? "unverified_partial_selection" : "verified_full",
    warning_zh: partial ? "部分勾选改动未经完整试启动验证" : null } };
}

function selectCard(input: string, instance_id?: string): Card {
  if (/熔断|\/limit/.test(input)) return { kind: "circuit_breaker", card: { message: "演练轮次达到上限。", extra_turns: 10 } };
  if (/蓝图|整合包|\/pack/.test(input)) return { kind: "blueprint", card: {
    title: "整合包构筑蓝图", mc_version: "1.21.4", loader: "Fabric",
    steps: ["核对兼容依赖", "在隔离副本安装并试启动", "审阅差异后应用所选改动"],
  } };
  if (instance_id && /副本|迁移|\/diff/.test(input)) {
    const clone_id = `clone_${crypto.randomUUID()}`;
    const rev = mockInstances.find((item) => item.id === instance_id)?.mutation_rev ?? 0;
    cloneReports.set(clone_id, { clone_id, source_instance_id: instance_id, base_mutation_rev: rev, current_formal_rev: rev,
      has_conflicts: false, trial_verified: true, verification_status: "verified_full", warning_zh: null,
      entries: ["config/diagnostics.txt", "mods/compatibility.jar"].map((rel_path) => ({
        rel_path, kind: "modified", base_sha256: null, clone_sha256: "1".repeat(64),
        current_formal_sha256: null, conflicts_with_formal: false,
      })) });
    return { kind: "clone_diff", card: diff(clone_id) };
  }
  return { kind: "approval", card: { tool_name: "jar.inspect", target_summary: "演练当前项目的模组体检",
    risk_summary: "确认后继续预览诊断流程。" } };
}

export function resolvePreviewFeedback(requestId: string, decision: FeedbackDecision, items?: string[]) {
  feedbackResolvers.get(requestId)?.({ decision, items });
}

function waitForFeedback(event: DesktopAiFeedbackEvent, signal: AbortSignal, events: PreviewEvents): Promise<Result> {
  return new Promise((resolve) => {
    function finish(reply: Result) {
      clearTimeout(timer);
      feedbackResolvers.delete(event.request_id);
      events.clear(event.request_id);
      signal.removeEventListener("abort", cancel);
      resolve(reply);
    }
    const cancel = () => finish({ decision: "cancelled" });
    const timer = setTimeout(() => finish({ decision: "timeout" }), 120_000);
    feedbackResolvers.set(event.request_id, finish);
    signal.addEventListener("abort", cancel, { once: true });
    if (signal.aborted) cancel();
    else events.publish({ topic: "ai.feedback_requested", payload: event });
  });
}

const delay = (ms: number) => new Promise<void>((resolve) => setTimeout(resolve, ms));

async function send(session: SessionOpen, raw: unknown, events: PreviewEvents): Promise<TurnOutcome> {
  const input = typeof raw === "string" ? safeText(raw.trim()) : "";
  if (!input) throw previewError("INVALID_PARAMS", "请输入消息。");
  const { session_id, scope } = session;
  if (active.has(session_id)) throw previewError("INSTANCE_BUSY", "该会话正在执行。");
  const controller = new AbortController();
  active.set(session_id, controller);
  const turn_id = `turn_${crypto.randomUUID()}`;
  const instance = scope.kind === "instance" ? mockInstances.find((entry) => entry.id === scope.instance_id) : undefined;
  const identity = { session_id, turn_id };
  const emit = (event: Emission) => events.publish({ topic: "ai.stream_delta", payload: { ...identity, ...event } });
  const append = (event: DiaryEvent) => session.events.push(event);
  append({ type: "user_input", turn_id, text: input, attached_run_id: null, created_at: now() });

  try {
    await delay(125);
    const reasoning_content = "先检查当前项目，再根据确认结果给出处理步骤。";
    if (!controller.signal.aborted) {
      emit({ kind: "reasoning", delta: reasoning_content });
      append({ type: "assistant_reasoning", turn_id, reasoning_content, duration_ms: 125, redacted: false, created_at: now() });
    }
    if (controller.signal.aborted) return { turn_id, text: "", usage: [], turn_snapshot_refs: [], status: { kind: "cancelled" } };
    const card = selectCard(input, instance?.id);
    const tool_name = card.kind === "clone_diff" ? "instance.apply_clone" : "jar.inspect";
    const tool = { call_id: `call_${crypto.randomUUID()}`, call_index: 0 };
    emit({ kind: "tool_call", ...tool, tool_name });
    append({ type: "tool_call", turn_id, ...tool, tool_name, arguments: {}, created_at: now() });
    const request_id = `feedback_${crypto.randomUUID()}`;
    append({ type: "feedback_requested", turn_id, request_id, card_kind: card.kind, payload: card.card, created_at: now() });
    const reply = await waitForFeedback({ ...identity, request_id, card }, controller.signal, events);
    append({ type: "feedback_resolved", turn_id, request_id, decision: reply.decision,
      selected_items: reply.items ?? null, created_at: now() });
    if (card.kind === "clone_diff") cloneReports.delete(card.card.report.clone_id);

    const decision = controller.signal.aborted ? "cancelled" : reply.decision;
    const status = { approved: "OK", denied: "APPROVAL_DENIED", timeout: "APPROVAL_TIMEOUT", interrupted: "INTERRUPTED", cancelled: "CANCELLED" } as const;
    const artifact_id = decision === "approved" ? `artifact_${crypto.randomUUID()}` : null;
    if (artifact_id) artifacts.set(artifactKey(session_id, artifact_id), Array.from({ length: 175 }, (_, index) =>
      `[${String(index + 1).padStart(3, "0")}] 预览检查 · Java 与加载器元数据 · <USER_HOME>`));
    emit({ kind: "tool_result", ...tool, tool_name, status: status[decision], artifact_id });
    append({ type: "tool_result", turn_id, ...tool, status: status[decision], synthetic: decision !== "approved",
      artifact_id, content: "浏览器预览结果", created_at: now() });

    const parts = decision === "approved" ? ["预览检查已完成。", " 可打开产物查看分页结果。"] : ["已结束本轮预览。"];
    let text = "";
    for (const delta of parts) {
      if (controller.signal.aborted) break;
      emit({ kind: "text", delta });
      text += delta;
      await delay(180);
    }
    const anchors: TurnSnapshotRef[] = [];
    if (!controller.signal.aborted && decision === "approved" && instance && card.kind === "clone_diff" && reply.items?.length !== 0) {
      const anchor = { turn_id, instance_id: instance.id, snapshot_id: `snap_${crypto.randomUUID()}`,
        base_rev: instance.mutation_rev, last_rev: ++instance.mutation_rev, interrupted_by_external_write: false, target_fingerprints: {} };
      session.latest_turn_snapshot_ref = anchor;
      session.can_undo = true;
      anchors.push(anchor);
      append({ type: "turn_snapshot_ref", ...anchor });
      emit({ kind: "turn_snapshot_ref", turn_snapshot_ref: anchor, can_undo: true });
    }
    emit({ kind: "usage", ...usage });
    append({ type: "assistant_text", turn_id, text, usage, created_at: now() });
    return { turn_id, text, usage: [usage], turn_snapshot_refs: anchors,
      status: controller.signal.aborted ? { kind: "cancelled" }
        : decision === "approved" ? { kind: "completed" } : { kind: "stopped_by_feedback", decision } };
  } finally { active.delete(session_id); }
}

export function readPreviewArtifact(sessionId: string, artifactId: string, offset: number, limit: number): ArtifactPage {
  const artifact = artifacts.get(artifactKey(sessionId, artifactId));
  if (!artifact) throw previewError("SANDBOX_VIOLATION", "会话产物不可访问。");
  const lines = artifact.slice(offset, offset + limit);
  return { artifact_id: artifactId, offset_line: offset, limit_lines: limit, total_lines: artifact.length,
    has_more: offset + lines.length < artifact.length, lines };
}

export function previewAiCall(command: string, p: Params, enabled: boolean, events: PreviewEvents): unknown {
  switch (command) {
    case "ai.profile_list": return { ai_enabled: enabled, profiles: [...profiles.values()] };
    case "ai.profile_upsert": {
      const id = String(p.id);
      const previous = profiles.get(id);
      const url = new URL(String(p.base_url));
      if (url.username || url.password || url.hash || url.search) throw previewError("INVALID_PARAMS", "接口地址应为不含凭据的根地址。");
      const profile: AiProfileSafeView = {
        id, name: String(p.name), base_url: url.href, model_id: String(p.model_id), role: String(p.role ?? "primary"),
        context_window: Number(p.context_window ?? 65536),
        reasoning_replay_policy: (p.reasoning_replay_policy ?? "auto") as AiProfileSafeView["reasoning_replay_policy"],
        is_active: p.is_active === true, has_api_key: Boolean(typeof p.api_key === "string" && p.api_key.trim())
          || Boolean(previous && new URL(previous.base_url).origin === url.origin && previous.has_api_key),
      };
      if (profile.is_active) for (const item of profiles.values()) if (item.role === profile.role) item.is_active = false;
      profiles.set(id, profile);
      return profile;
    }
    case "ai.profile_delete": {
      const id = String(p.id);
      return { id, deleted: profiles.delete(id) };
    }
    case "ai.profile_test": return { ok: true, latency_ms: 24, model_id: p.model_id ?? profiles.get(String(p.id))?.model_id ?? "preview",
      message: "浏览器预览连接测试通过" };
    case "ai.session_list": {
      const scope = scopeOf(p);
      return { sessions: [...sessions.values()].filter((item) =>
        sessionKey(item.scope, "") === sessionKey(scope, "")).map(summary).sort((a, b) => b.modified_at - a.modified_at) };
    }
    case "ai.session_open": {
      const session = open(scopeOf(p), String(p.session_id ?? `ses_${crypto.randomUUID()}`));
      const anchor = session.latest_turn_snapshot_ref;
      const rev = anchor && mockInstances.find(({ id }) => id === anchor.instance_id)?.mutation_rev;
      if (anchor && session.can_undo && rev !== anchor.last_rev) {
        anchor.interrupted_by_external_write = true;
        session.can_undo = false;
      }
      return session;
    }
    case "ai.session_fork": {
      const scope = scopeOf(p);
      const source_session_id = String(p.source_session_id);
      const source = sessions.get(sessionKey(scope, source_session_id));
      const from_seq = Number(p.from_seq);
      if (!source || !Number.isInteger(from_seq) || from_seq < 0 || from_seq >= source.events.length) {
        throw previewError("INVALID_PARAMS", "会话分叉位置无效。");
      }
      const next = open(scope, String(p.new_session_id ?? `ses_${crypto.randomUUID()}`));
      const meta = next.events[0];
      if (meta.type === "session_meta") meta.forked_from = { session_id: source_session_id, from_seq };
      const prefix = structuredClone(source.events.slice(1, from_seq + 1));
      for (const event of prefix) {
        if (event.type !== "tool_result" || !event.artifact_id) continue;
        const artifact = artifacts.get(artifactKey(source_session_id, event.artifact_id));
        if (artifact) artifacts.set(artifactKey(next.session_id, event.artifact_id), artifact);
      }
      next.events.push(...prefix);
      return { session_id: next.session_id, scope, source_session_id, from_seq, events: next.events } satisfies SessionFork;
    }
    case "ai.send_message": {
      if (!enabled || !profiles.has(String(p.profile_id ?? "preview"))) throw previewError("NOT_FOUND", "未找到模型档案。");
      return send(open(scopeOf(p), String(p.session_id)), p.text, events);
    }
    case "ai.cancel": {
      const session_id = String(p.session_id);
      const controller = active.get(session_id);
      controller?.abort();
      return { session_id, cancelled: Boolean(controller) };
    }
    case "ai.undo_turn": {
      const session = sessions.get(sessionKey(scopeOf(p), String(p.session_id)));
      const anchor = session?.latest_turn_snapshot_ref;
      const instance = mockInstances.find(({ id }) => id === p.instance_id);
      if (!instance || !anchor || anchor.turn_id !== p.turn_id || anchor.instance_id !== instance.id) {
        throw previewError("NOT_FOUND", "未找到待撤回的记录。");
      }
      const interrupted = !session.can_undo || anchor.last_rev !== instance.mutation_rev;
      if (interrupted) anchor.interrupted_by_external_write = true;
      else instance.mutation_rev++;
      session.can_undo = false;
      events.publish({ topic: "ai.stream_delta", payload: { session_id: session.session_id, turn_id: anchor.turn_id,
        kind: "turn_snapshot_ref", turn_snapshot_ref: anchor, can_undo: false } });
      return {
        outcome: interrupted
          ? { status: "interrupted_by_external_write", message: "检测到外部修改，请前往快照恢复。" }
          : { status: "rolled_back" },
        turn_snapshot_ref: anchor,
      } satisfies UndoResult;
    }
    case "ai.evaluate_clone_diff_card": return diff(String(p.clone_id), p.selected_paths);
    case "artifact.read": throw previewError("SANDBOX_VIOLATION", "读取产物需要绑定会话。");
    default: throw previewError("NOT_FOUND", "未知助手命令。");
  }
}
