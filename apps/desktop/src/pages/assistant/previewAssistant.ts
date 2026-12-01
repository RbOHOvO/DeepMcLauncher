/** 浏览器预览用的精简助手运行时：流式对话、分叉、压缩、权限模式与模型自动拉取。 */
import { safePreviewText } from "@/api/mockRedaction";
import { mockInstances, previewError, previewModInspection } from "@/api/mockData";
import type {
  AiProfileSafeView, AiStreamDeltaEvent, DesktopAiFeedbackEvent, DmcEventEnvelope,
  FeedbackDecision, TurnSnapshotRef,
} from "@/api/types";
import type { ArtifactPage } from "./chat/ArtifactReader";
import {
  buildPreviewSnapshot, cleanSnippet, seedShowcase, initialPreviewProfiles, previewFetchedModels, previewTools, previewUsage, previewWorkspaceFiles,
} from "./previewFixtures";
import { presetStep, previewTurnPreset, presetReply } from "./previewPresets";
import { tryPreviewPluginCall } from "./previewPlugins";
import { getPreviewMemory, setPreviewMemory } from "./previewMemory";
import {
  sessionKey, type DiaryEvent, type HarnessMode, type ReasoningEffort, type SessionFork,
  type SessionOpen, type SessionScope, type SessionSummary, type TurnOutcome, type UndoResult,
} from "./sessionTypes";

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

const profiles = new Map<string, AiProfileSafeView>(initialPreviewProfiles);
const sessions = new Map<string, SessionOpen>();
const artifacts = new Map<string, string[]>();
const usage = previewUsage;
const artifactKey = (sessionId: string, artifactId: string) => `${sessionId}:${artifactId}`;
const feedbackResolvers = new Map<string, (reply: Result) => void>();
const active = new Map<string, AbortController>();
const cloneReports = new Map<string, CloneDiff["report"]>();
const now = () => Date.now();

function scopeOf(p: Params): SessionScope {
  const scope = p.scope;
  if (typeof scope === "object" && scope !== null && "kind" in scope) {
    if (scope.kind === "global") return { kind: "global" };
    if (scope.kind === "instance" && "instance_id" in scope && typeof scope.instance_id === "string"
      && mockInstances.some((instance) => instance.id === scope.instance_id)) {
      return { kind: "instance", instance_id: scope.instance_id };
    }
  }
  throw previewError("INVALID_PARAMS", "请选择有效的会话作用域。");
}

function open(scope: SessionScope, session_id: string) {
  const key = sessionKey(scope, session_id);
  let session = sessions.get(key);
  if (!session) {
    session = {
      session_id, scope, latest_turn_snapshot_ref: null, can_undo: false,
      events: [
        { type: "session_meta", session_id, scope, created_at: now(), forked_from: null },
        { type: "session_context", snapshot: buildPreviewSnapshot(scope, mockInstances) },
      ],
    };
    sessions.set(key, session);
  }
  return session;
}

seedShowcase(open({ kind: "instance", instance_id: "01" }, "ses_preview_dsh"));

function summary(session: SessionOpen): SessionSummary {
  const meta = session.events[0];
  const last = [...session.events].reverse().find((event) => event.type === "user_input");
  return {
    session_id: session.session_id, scope: session.scope, event_count: session.events.length,
    created_at: meta.type === "session_meta" ? meta.created_at : 0, modified_at: last?.created_at ?? now(),
    forked_from: meta.type === "session_meta" ? meta.forked_from : null,
    last_user_preview: last?.text.slice(0, 80) ?? null,
  };
}

function diff(clone_id: string, paths?: unknown): CloneDiff {
  const report = cloneReports.get(clone_id);
  if (!report) throw previewError("NOT_FOUND", "预览副本已关闭。");
  const selected_paths = report.entries.map(({ rel_path }) => rel_path).filter((p) => !Array.isArray(paths) || paths.includes(p));
  const partial = selected_paths.length < report.entries.length;
  return {
    report,
    selection: {
      selected_paths, verification_status: partial ? "unverified_partial_selection" : "verified_full",
      warning_zh: partial ? "部分勾选改动未经完整试启动验证" : null,
    },
  };
}

function selectCard(input: string, instance_id?: string, repairMode = false): Card {
  if (/熔断/.test(input)) return { kind: "circuit_breaker", card: { message: "本轮工具调用达到上限。", extra_turns: 10 } };
  if (instance_id && (repairMode || /副本|差异/.test(input))) {
    const clone_id = `clone_${crypto.randomUUID()}`;
    const rev = mockInstances.find((item) => item.id === instance_id)?.mutation_rev ?? 0;
    cloneReports.set(clone_id, {
      clone_id, source_instance_id: instance_id, base_mutation_rev: rev, current_formal_rev: rev,
      has_conflicts: false, trial_verified: true, verification_status: "verified_full", warning_zh: null,
      entries: ["config/sodium-options.json", "mods/compatibility.jar"].map((rel_path) => ({
        rel_path, kind: "modified", base_sha256: null, clone_sha256: "1".repeat(64),
        current_formal_sha256: null, conflicts_with_formal: false,
      })),
    });
    return { kind: "clone_diff", card: diff(clone_id) };
  }
  return { kind: "approval", card: { tool_name: "workspace.edit", target_summary: "options.txt", risk_summary: "修改目标文件" } };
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
async function send(
  session: SessionOpen, p: Params, events: PreviewEvents,
): Promise<TurnOutcome> {
  const preset = previewTurnPreset(p.preset_id, session.scope);
  const raw = typeof p.text === "string" ? safePreviewText(p.text.trim()) : "";
  const input = preset && (!raw || raw === "/" + preset.cmd) ? "请执行「" + preset.name + "」工作流。" : raw;
  if (!input) throw previewError("INVALID_PARAMS", "请输入消息。");
  const mode = preset && ["builtin.pack", "builtin.migrate"].includes(preset.id) ? "plan" : (p.mode as HarnessMode) ?? "default";
  const effort = (p.effort as ReasoningEffort) ?? "auto";
  const attached_run_id = typeof p.attached_run_id === "string" ? p.attached_run_id : null;
  const { session_id, scope } = session;
  if (active.has(session_id)) throw previewError("INSTANCE_BUSY", "该会话正在执行。");
  const controller = new AbortController();
  active.set(session_id, controller);
  const turn_id = `turn_${crypto.randomUUID()}`;
  const instance = scope.kind === "instance" ? mockInstances.find((entry) => entry.id === scope.instance_id) : undefined;
  const identity = { session_id, turn_id };
  const emit = (event: Emission) => events.publish({ topic: "ai.stream_delta", payload: { ...identity, ...event } });
  const append = (event: DiaryEvent) => session.events.push(event);
  const repairMode = p.repair_mode === true || attached_run_id !== null
    || session.events.some((event) => event.type === "repair_mode_enabled");
  append({ type: "turn_profile_selected", turn_id, profile_id: String(p.profile_id ?? "preview") });
  if (repairMode) append({ type: "repair_mode_enabled", turn_id, instance_id: instance?.id, created_at: now() });
  if (preset) append({ type: "turn_preset_applied", turn_id, id: preset.id,
    template_revision: preset.template_revision, instruction: preset.system_template });
  append({ type: "user_input", turn_id, text: input, attached_run_id, created_at: now() });
  try {
    await delay(120);
    if (effort !== "off" && !controller.signal.aborted) {
      const reasoning_content = mode === "plan" ? "只读核对状态并输出方案。" : "检查版本状态后执行。";
      emit({ kind: "reasoning", delta: reasoning_content });
      append({ type: "assistant_reasoning", turn_id, reasoning_content, duration_ms: 120, redacted: false, created_at: now() });
    }
    if (controller.signal.aborted) return { turn_id, text: "", usage: [], turn_snapshot_refs: [], status: { kind: "cancelled" } };

    const workflow = preset && presetStep(preset, mode === "plan", instance?.id);
    const card = workflow ? workflow.card : selectCard(input, instance?.id, repairMode);
    const tool_name = workflow?.tool_name ?? (mode === "plan" ? "jar.inspect"
      : card?.kind === "clone_diff" ? "instance.apply_clone" : "workspace.edit");
    const tool = { call_id: `call_${crypto.randomUUID()}`, call_index: 0 };
    emit({ kind: "tool_call", ...tool, tool_name });
    append({ type: "tool_call", turn_id, ...tool, tool_name, arguments: workflow?.args ?? { instance_id: instance?.id ?? "01" }, created_at: now() });

    let decision: FeedbackDecision = "approved";
    let items: string[] | undefined;
    if (card && mode !== "plan" && (mode === "default" || card.kind !== "approval")) {
      const request_id = `feedback_${crypto.randomUUID()}`;
      append({ type: "feedback_requested", turn_id, request_id, card_kind: card.kind, payload: card.card, created_at: now() });
      const reply = await waitForFeedback({ ...identity, request_id, card }, controller.signal, events);
      append({ type: "feedback_resolved", turn_id, request_id, decision: reply.decision, selected_items: reply.items ?? null, created_at: now() });
      decision = controller.signal.aborted ? "cancelled" : reply.decision;
      items = reply.items;
    }
    if (card?.kind === "clone_diff") cloneReports.delete(card.card.report.clone_id);

    const status = { approved: "OK", denied: "APPROVAL_DENIED", timeout: "APPROVAL_TIMEOUT", interrupted: "INTERRUPTED", cancelled: "CANCELLED" } as const;
    const artifact_id = decision === "approved" ? `artifact_${crypto.randomUUID()}` : null;
    if (artifact_id) artifacts.set(artifactKey(session_id, artifact_id), Array.from({ length: 160 }, (_, index) =>
      `[${String(index + 1).padStart(3, "0")}] 输出 · mode=${mode} · <USER_HOME>`));
    emit({ kind: "tool_result", ...tool, tool_name, status: status[decision], artifact_id });
    append({ type: "tool_result", turn_id, ...tool, status: status[decision], synthetic: decision !== "approved",
      artifact_id, content: { ok: decision === "approved", mode }, created_at: now() });

    const text = decision === "approved"
      ? (preset ? presetReply(preset, mode === "plan", items?.[0]) : mode === "plan" ? "只读分析完成，未改动文件。" : "操作已完成。")
      : "已停止本轮执行。";
    if (!controller.signal.aborted) {
      emit({ kind: "text", delta: text });
      await delay(80);
    }
    const anchors: TurnSnapshotRef[] = [];
    if (!controller.signal.aborted && decision === "approved" && instance && card?.kind === "clone_diff" && items?.length !== 0) {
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
  const pluginResult = tryPreviewPluginCall(command, p);
  if (pluginResult !== undefined) return pluginResult;
  switch (command) {
    case "ai.profile_list": return { ai_enabled: enabled, profiles: [...profiles.values()] };
    case "ai.profile_upsert": {
      const id = String(p.id);
      const previous = profiles.get(id);
      const url = new URL(String(p.base_url));
      if (url.username || url.password || url.hash || url.search) throw previewError("INVALID_PARAMS", "接口地址应为不含凭据的根地址。");
      const profile: AiProfileSafeView = {
        id, name: String(p.name), base_url: url.href, model_id: String(p.model_id), role: String(p.role ?? "primary"),
        context_window: Number(p.context_window ?? 1_048_576),
        reasoning_replay_policy: (p.reasoning_replay_policy ?? "auto") as AiProfileSafeView["reasoning_replay_policy"],
        is_active: p.is_active === true, has_api_key: Boolean(typeof p.api_key === "string" && p.api_key.trim())
          || Boolean(previous && new URL(previous.base_url).origin === url.origin && previous.has_api_key),
      };
      if (profile.is_active) for (const item of profiles.values()) if (item.role === profile.role) item.is_active = false;
      profiles.set(id, profile);
      return profile;
    }
    case "ai.profile_delete": return { id: String(p.id), deleted: profiles.delete(String(p.id)) };
    case "ai.profile_test": return { ok: true, latency_ms: 24, model_id: p.model_id ?? "preview", message: "连接测试通过" };
    case "ai.profile_models": {
      const target = typeof p.base_url === "string" && p.base_url.trim() ? p.base_url.trim() : profiles.get(String(p.id ?? ""))?.base_url ?? "https://api.deepseek.com/v1";
      const list = previewFetchedModels(target);
      return { ok: true, latency_ms: 22, models: list, message: `已获取 ${list.length} 个模型` };
    }
    case "ai.session_list": {
      const scope = scopeOf(p);
      return { sessions: [...sessions.values()].filter((i) => sessionKey(i.scope, "") === sessionKey(scope, "")).map(summary).sort((a, b) => b.modified_at - a.modified_at) };
    }
    case "ai.session_open": {
      const scope = scopeOf(p);
      if (p.create_if_missing === false) {
        if (typeof p.session_id !== "string" || !p.session_id.trim()) {
          throw previewError("INVALID_PARAMS", "仅打开已有会话时必须提供 session_id。");
        }
        const existing = sessions.get(sessionKey(scope, p.session_id));
        if (!existing) throw previewError("NOT_FOUND", "未找到会话。");
        return existing;
      }
      return open(scope, String(p.session_id ?? `ses_${crypto.randomUUID()}`));
    }
    case "ai.undo_status": {
      const session = sessions.get(sessionKey(scopeOf(p), String(p.session_id)));
      if (!session) throw previewError("NOT_FOUND", "未找到会话。");
      const anchor = session.latest_turn_snapshot_ref;
      const instance = mockInstances.find(({ id }) => id === anchor?.instance_id);
      return { latest_turn_snapshot_ref: anchor, can_undo: session.can_undo && anchor?.last_rev === instance?.mutation_rev };
    }
    case "ai.session_fork": {
      const scope = scopeOf(p), source_session_id = String(p.source_session_id), source = sessions.get(sessionKey(scope, source_session_id)), from_seq = Number(p.from_seq);
      if (!source || !Number.isInteger(from_seq) || from_seq < 0 || from_seq >= source.events.length) throw previewError("INVALID_PARAMS", "会话分叉位置无效。");
      const next = open(scope, String(p.new_session_id ?? `ses_${crypto.randomUUID()}`));
      next.events = [{ type: "session_meta", session_id: next.session_id, scope, created_at: now(), forked_from: { session_id: source_session_id, from_seq } }, ...structuredClone(source.events.slice(1, from_seq + 1))];
      return { session_id: next.session_id, scope, source_session_id, from_seq, events: next.events } satisfies SessionFork;
    }
    case "ai.session_delete": return { session_id: String(p.session_id), deleted: sessions.delete(sessionKey(scopeOf(p), String(p.session_id))) };
    case "ai.session_compact": {
      const scope = scopeOf(p);
      const id = String(p.session_id);
      const session = sessions.get(sessionKey(scope, id));
      if (!session) throw previewError("NOT_FOUND", "未找到会话。");
      const keep = typeof p.keep_recent_turns === "number" ? Math.max(1, Math.floor(p.keep_recent_turns)) : 4;
      const userIdxs = session.events.map((e, i) => e.type === "user_input" ? i : -1).filter((i) => i >= 0);
      if (userIdxs.length <= keep) {
        return { session_id: id, compacted: false, event_count: session.events.length, message: "历史轮次不足，无需压缩。" };
      }
      const through = userIdxs[userIdxs.length - keep] - 1;
      const summary_card = {
        current_instance: scope.kind === "instance" ? scope.instance_id : null,
        active_clone: null, active_runs: [],
        core_problem_and_inspection: "已归纳历史诊断记录与模组状态。",
        tried_and_failed: [], next_plan: "按最新提问继续。",
      };
      session.events.push({ type: "compaction", summary_card, compacted_through_seq: through, created_at: now() });
      return { session_id: id, compacted: true, event_count: session.events.length, summary_card, message: "已压缩上下文。" };
    }
    case "ai.tools_list": return { tools: previewTools };
    case "ai.memory_get": return getPreviewMemory(p);
    case "ai.memory_set": return setPreviewMemory(p);
    case "ai.session_search": {
      const q = String(p.query ?? "").trim().toLowerCase();
      if (!q) return { query: "", hits: [] };
      const hits = [...sessions.values()].flatMap((s) => {
        const hitEv = s.events.find((e) =>
          (e.type === "user_input" && e.text.toLowerCase().includes(q))
          || (e.type === "assistant_text" && e.text.toLowerCase().includes(q)));
        if (!hitEv) return [];
        const txt = hitEv.type === "user_input" || hitEv.type === "assistant_text" ? hitEv.text : "";
        const instId = s.scope.kind === "instance" ? s.scope.instance_id : null;
        const instName = instId
          ? (mockInstances.find((i) => i.id === instId)?.name ?? instId)
          : "全局助手";
        return [{
          session_id: s.session_id, scope: s.scope,
          scope_name: instName,
          modified_at: summary(s).modified_at, match_count: 1,
          matched_turn_id: "turn_id" in hitEv ? hitEv.turn_id : null,
          matched_role: hitEv.type === "user_input" ? "user" : "assistant",
          snippet: cleanSnippet(txt).slice(0, 100), last_user_preview: summary(s).last_user_preview,
        }];
      });
      return { query: String(p.query ?? ""), hits };
    }
    case "ai.read_image": return { session_id: String(p.session_id ?? ""), attachment_id: String(p.attachment_id ?? ""), mime_type: "image/png", data_url: "" };
    case "ai.workspace_files": {
      const scope = scopeOf(p);
      if (scope.kind !== "instance") return { files: [] };
      const q = String(p.query ?? "").trim().toLowerCase();
      const mods = previewModInspection(scope.instance_id).outer_jars.map(({ source }) => `mods/${source.file_name}`);
      return { files: [...previewWorkspaceFiles, ...mods].filter((f) => !q || f.toLowerCase().includes(q)) };
    }
    case "ai.send_message": {
      if (!enabled || !profiles.has(String(p.profile_id ?? "preview"))) throw previewError("NOT_FOUND", "未找到模型档案。");
      return send(open(scopeOf(p), String(p.session_id)), p, events);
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
        throw previewError("NOT_FOUND", "未找到待撤回记录。");
      }
      const interrupted = !session.can_undo || anchor.last_rev !== instance.mutation_rev;
      if (interrupted) anchor.interrupted_by_external_write = true;
      else instance.mutation_rev++;
      session.can_undo = false;
      events.publish({ topic: "ai.stream_delta", payload: { session_id: session.session_id, turn_id: anchor.turn_id,
        kind: "turn_snapshot_ref", turn_snapshot_ref: anchor, can_undo: false } });
      return {
        outcome: interrupted ? { status: "interrupted_by_external_write", message: "文件已在外部修改，请前往快照恢复。" } : { status: "rolled_back" },
        turn_snapshot_ref: anchor,
      } satisfies UndoResult;
    }
    case "ai.evaluate_clone_diff_card": return diff(String(p.clone_id), p.selected_paths);
    case "artifact.read": throw previewError("SANDBOX_VIOLATION", "读取产物需要绑定会话。");
    default: throw previewError("NOT_FOUND", "未知助手命令。");
  }
}
