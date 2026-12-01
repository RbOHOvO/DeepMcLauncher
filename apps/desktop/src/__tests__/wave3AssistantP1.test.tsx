//! 验证重载后的交互、不同会话的输入草稿、发送竞态与只读会话恢复。
import { act, type ComponentProps } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import * as api from "@/api/dmc";
import { config } from "@/api/mockConfig";
import { mockInstances } from "@/api/mockData";
import type { DesktopAiFeedbackEvent, DmcError } from "@/api/types";
import { ContextMenuProvider } from "@/components/ContextMenu";
import AssistantWorkspace from "@/pages/assistant/AssistantWorkspace";
import { ChatStream } from "@/pages/assistant/chat/ChatStream";
import { ComposerInput } from "@/pages/assistant/ComposerInput";
import { clearComposerDraft, composerDraftKey } from "@/pages/assistant/composerDrafts";
import { initialPreviewProfiles } from "@/pages/assistant/previewFixtures";
import { openSession } from "@/pages/assistant/sessionActions";
import {
  sessionKey, type PendingImage, type PresetEntry, type PresetList, type SessionOpen, type SessionScope,
  type SessionSummary, type TurnOutcome,
} from "@/pages/assistant/sessionTypes";
import { clearTurnState, startTurn, streamFor } from "@/pages/assistant/turnStream";
import { queueFor } from "@/pages/assistant/turnQueue";
import { aiSessionOpenKey, invalidatePrefix, peekCached } from "@/state/dataCache";
import { prewarmAssistantPage } from "@/state/prewarm";
import { AppProvider, useAppActions } from "@/state/store";
import type { AppActions } from "@/state/types";
import { button, deferred, editField } from "./wave1bDom";

vi.mock("@/pages/assistant/ComposerInput", async (original) => {
  const actual = await original<typeof import("@/pages/assistant/ComposerInput")>();
  return { ...actual, ComposerInput: vi.fn(actual.ComposerInput) };
});

const globalScope: SessionScope = { kind: "global" };
const profile = initialPreviewProfiles[0][1];
const opts = { features: { ai_workbench: true }, ui_slots: [] };
const noop = () => {};
const failure = (code: DmcError["code"], message: string): DmcError => ({ code, message, retryable: false });
const scopeOf = (instance_id: string): SessionScope => ({ kind: "instance", instance_id });
const makeSession = (session_id: string, scope: SessionScope = globalScope): SessionOpen => ({
  session_id, scope, can_undo: false, latest_turn_snapshot_ref: null, events: [],
});
const makeSummary = (session: SessionOpen, title: string): SessionSummary => ({
  session_id: session.session_id, scope: session.scope, last_user_preview: title,
  event_count: 2, created_at: 1, modified_at: 2, forked_from: null,
});
const completed = (turn_id: string): TurnOutcome => ({
  turn_id, status: { kind: "completed" }, text: "完成", usage: [], turn_snapshot_refs: [],
});
const testImage = (name: string): PendingImage => ({
  id: name, data_url: "data:image/png;base64,AA==", mime_type: "image/png",
  data_base64: "AA==", size_bytes: 1, file_name: name,
});

let host: HTMLDivElement;
let root: Root;
let actions: AppActions;
let worlds: typeof mockInstances;
let summaries: SessionSummary[];
let reads: Map<string, SessionOpen | DmcError>;
let extraCall: (command: string, params: Record<string, unknown>) => unknown;
let touched: SessionOpen[];
let stopPending: (requestId: string) => void;

function Controls() {
  actions = useAppActions();
  return null;
}

function track(session: SessionOpen) {
  touched.push(session);
  return session;
}

function chat(session: SessionOpen, overrides: Partial<ComponentProps<typeof ChatStream>> = {}) {
  const props: ComponentProps<typeof ChatStream> = {
    initial: session, expectedScope: session.scope, title: "会话", scopeLabel: "全局",
    archived: false, sidebarCollapsed: false, profiles: [profile], chosenProfile: profile.id,
    mode: "default", effort: "auto", onSelectProfile: noop, onMode: noop, onEffort: noop,
    onToggleSidebar: noop, onToggleTools: noop, onOpenMemory: noop, onSettled: noop, onCreate: noop,
    onToggleArchive: noop, onFork: noop, onBranchSend: noop, onConfigure: noop, onOpenVersion: noop,
    onToast: noop, onTelemetry: noop,
  };
  return <ChatStream key={session.session_id} {...props} {...overrides} />;
}

async function mount(component: React.ReactNode) {
  await act(() => root.render(<AppProvider><ContextMenuProvider>
    <Controls />{component}
  </ContextMenuProvider></AppProvider>));
}

async function workspace() {
  await mount(<AssistantWorkspace />);
  await act(() => actions.navigate("assistant"));
  await act(() => vi.dynamicImportSettled());
}

function composer() {
  return host.querySelector<HTMLTextAreaElement>('[aria-label="输入消息"]')!;
}

function attach(...images: PendingImage[]) {
  act(() => vi.mocked(ComposerInput).mock.calls.at(-1)![0].onImagesChange!(images));
}

async function submit() {
  await act(() => {
    composer().form!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
  });
}

const sent = () => vi.mocked(api.dmcCall).mock.calls.filter(([command]) => command === "ai.send_message");

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  Object.defineProperty(HTMLElement.prototype, "scrollIntoView", { configurable: true, value: noop });
  host = document.createElement("div");
  document.body.append(host);
  root = createRoot(host);
  worlds = [];
  summaries = [];
  reads = new Map();
  touched = [];
  stopPending = noop;
  extraCall = () => undefined;
  vi.clearAllMocks();
  for (const command of ["ai.session_open:", "ai.session_list:", "ai.presets_list:", "ai.profile_list:"]) {
    invalidatePrefix(command, false);
  }
  vi.spyOn(api, "subscribeDmcEvents").mockResolvedValue(noop);
  vi.spyOn(api, "fetchPendingApprovals").mockResolvedValue({ l3: [], ai_feedback: [] });
  vi.spyOn(api, "resolveAiFeedback").mockImplementation(async (id) => {
    stopPending(id);
    return true;
  });
  vi.spyOn(api.mcHarness, "listPresets").mockResolvedValue({ revision: 0, presets: [] });
  vi.spyOn(api, "dmcCall").mockImplementation(async (command, input = {}) => {
    const override = extraCall(command, input);
    if (override !== undefined) return override;
    switch (command) {
      case "app.status": return opts;
      case "config.get": return config;
      case "auth.list": return { accounts: [], default_account_id: null };
      case "instance.list": return worlds;
      case "mc.list_active_runs":
      case "java.list": return [];
      case "tasks.list_active": return { tasks: [], installing_instances: [] };
      case "ai.profile_list": return { profiles: [profile], ai_enabled: true };
      case "ai.plugins_get": return { builtin_tools: [], mcp_servers: [], skills: [] };
      case "ai.workspace_files": return { files: [] };
      case "ai.session_list": return {
        sessions: summaries.filter(({ scope }) => sessionKey(scope, "") === sessionKey(input.scope as SessionScope, "")),
      };
      case "ai.session_open": {
        const read = reads.get(String(input.session_id));
        if (!read) throw failure("NOT_FOUND", "已删除");
        if ("code" in read) throw read;
        return read;
      }
      default: return [];
    }
  });
});

afterEach(async () => {
  await act(() => root.unmount());
  for (const session of touched) {
    clearTurnState(sessionKey(session.scope, session.session_id));
    clearComposerDraft(composerDraftKey(session.scope, session.session_id));
  }
  for (const scope of [globalScope, ...worlds.map(({ id }) => scopeOf(id))]) clearComposerDraft(composerDraftKey(scope));
  localStorage.clear();
  host.remove();
  vi.useRealTimers();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

it("FE P1-18 polls the read-only undo anchor while sending and clears only durably accepted text and images", async () => {
  vi.useFakeTimers();
  const session = track(makeSession("acceptance"));
  session.can_undo = true;
  session.latest_turn_snapshot_ref = {
    turn_id: "prior", snapshot_id: "anchor", instance_id: "world", base_rev: 1, last_rev: 2,
    interrupted_by_external_write: false, target_fingerprints: {},
  };
  reads.set(session.session_id, { ...session, events: [
    { type: "user_input", turn_id: "prior", text: "先前问题", created_at: 1, attached_run_id: null },
  ] });
  const undoStatus = deferred<Pick<SessionOpen, "can_undo" | "latest_turn_snapshot_ref">>();
  const rejected = deferred<unknown>();
  const accepted = deferred<TurnOutcome>();
  let sendCount = 0;
  extraCall = (command) => {
    if (command === "ai.undo_status") return undoStatus.promise;
    if (command === "ai.send_message") return ++sendCount === 1 ? rejected.promise : accepted.promise;
  };
  await mount(chat(session));
  await act(() => vi.advanceTimersByTimeAsync(2500));
  expect(api.dmcCall).toHaveBeenCalledWith("ai.undo_status", { scope: session.scope, session_id: session.session_id });
  expect(api.dmcCall).not.toHaveBeenCalledWith("ai.session_open", expect.anything());
  editField(composer(), "待发送");
  attach(testImage("draft.png"));
  await submit();
  expect(sent()).toHaveLength(1);
  expect(composer().value).toBe("待发送");
  expect(host.querySelector('[aria-label="待发送图片附件"] img')?.getAttribute("alt")).toBe("draft.png");
  await act(() => rejected.resolve(Promise.reject(failure("INSTANCE_BUSY", "发送未接受"))));
  expect(host.textContent).toContain("先前问题");
  expect(host.textContent).toContain("发送未接受");
  expect(composer().value).toBe("待发送");
  expect(host.querySelector('[aria-label="待发送图片附件"] img')).toBeTruthy();

  await submit();
  expect(sent()).toHaveLength(2);
  expect(sent()[1][1]).toMatchObject({ text: "待发送", images: [{ file_name: "draft.png" }] });
  editField(composer(), "发送期间写的新草稿");
  await act(() => accepted.resolve(completed("accepted")));
  expect(composer().value).toBe("发送期间写的新草稿");
  expect(host.querySelector('[aria-label="待发送图片附件"] img')).toBeNull();
  await act(() => undoStatus.resolve({ can_undo: false, latest_turn_snapshot_ref: null }));
});

it("FE P1-19 recovers the Rust approval and diff with an empty jobs map and a locked diary", async () => {
  const session = track(makeSession("waiting-after-reload"));
  summaries = [makeSummary(session, "正在等待")];
  reads.set(session.session_id, failure("INSTANCE_BUSY", "该会话已有正在执行的轮次"));
  const approval: DesktopAiFeedbackEvent = {
    request_id: "approval", session_id: session.session_id, turn_id: "current",
    card: { kind: "approval", card: { tool_name: "workspace.edit", risk_summary: "写入配置", target_summary: "待修改文件" } },
  };
  const diff: DesktopAiFeedbackEvent = {
    request_id: "diff", session_id: session.session_id, turn_id: "current",
    card: { kind: "clone_diff", card: {
      report: { clone_id: "c", source_instance_id: "world", base_mutation_rev: 1, current_formal_rev: 1,
        has_conflicts: false, trial_verified: true, warning_zh: null, verification_status: "verified_full",
        entries: [{ rel_path: "config/example.toml", kind: "modified", base_sha256: null,
          clone_sha256: null, current_formal_sha256: null, conflicts_with_formal: false }] },
      selection: { selected_paths: ["config/example.toml"], verification_status: "verified_full", warning_zh: null },
    } },
  };
  vi.mocked(api.fetchPendingApprovals).mockResolvedValue({ l3: [], ai_feedback: [
    approval, diff, { ...approval, request_id: "other", session_id: "unselected" },
  ] });
  await workspace();
  expect(streamFor(sessionKey(session.scope, session.session_id))).toBeUndefined();
  expect(host.querySelector('[aria-label="等待确认"]')).toBeTruthy();
  expect(host.querySelector('[aria-label="操作确认"]')).toBeTruthy();
  expect(host.querySelector('[aria-label="隔离副本变更"]')?.textContent).toContain("config/example.toml");
  expect(host.querySelectorAll('[aria-label="操作确认"]')).toHaveLength(1);
  await act(() => button(host, "批准").click());
  expect(api.resolveAiFeedback).toHaveBeenCalledWith("approval", "approved", undefined);
  expect(host.querySelector('[aria-label="操作确认"]')).toBeNull();
  stopPending = () => {
    reads.set(session.session_id, { ...session, events: [
      { type: "user_input", text: "已恢复的历史", created_at: 1, turn_id: "current", attached_run_id: null },
    ] });
  };
  await act(() => button(host, "应用所选改动").click());
  expect(host.querySelector('[aria-label="等待确认"]')).toBeNull();
  expect(host.textContent).toContain("已恢复的历史");
});

it("FE P1-20 starts a slash preset if the previous turn settles during preset resolution", async () => {
  const session = track(makeSession("async-slash"));
  reads.set(session.session_id, session);
  const first = deferred<TurnOutcome>();
  const preset = deferred<PresetList>();
  const entry: PresetEntry = {
    id: "user.scan", cmd: "scan", name: "检查", scope: "all", enabled: true,
    system_template: "检查配置", template_revision: 1, builtin: false,
  };
  vi.mocked(api.mcHarness.listPresets).mockReturnValue(preset.promise);
  let turnCount = 0;
  extraCall = (command) => {
    if (command === "ai.send_message") return ++turnCount === 1 ? first.promise : completed("second");
  };
  await mount(chat(session));
  await act(() => startTurn(session, "第一轮", profile.id, "default", "auto", () => noop));
  editField(composer(), "/scan 配置");
  await submit();
  expect(sent()).toHaveLength(1);
  await act(() => first.resolve(completed("first")));
  await act(() => preset.resolve({ revision: 1, presets: [entry] }));
  expect(sent()[1]?.[1]).toMatchObject({ preset_id: "user.scan", text: "配置", session_id: session.session_id });
  expect(queueFor(sessionKey(session.scope, session.session_id)).items).toEqual([]);
});

it("FE P1-21 preserves drafts and images on existing-session switches", async () => {
  const a = track(makeSession("session-a"));
  const b = track(makeSession("session-b"));
  summaries = [makeSummary(a, "会话甲"), makeSummary(b, "会话乙")];
  reads.set(a.session_id, a);
  reads.set(b.session_id, b);
  await workspace();
  editField(composer(), "只发送给甲");
  attach(testImage("a.png"));
  await act(() => button(host, "会话乙").click());
  expect(composer().value).toBe("");
  expect(host.querySelector('[aria-label="待发送图片附件"]')).toBeNull();
  editField(composer(), "只发送给乙");
  attach(testImage("b.png"));
  await act(() => button(host, "会话甲").click());
  expect(composer().value).toBe("只发送给甲");
  expect(host.querySelector('[aria-label="待发送图片附件"] img')?.getAttribute("alt")).toBe("a.png");
  await act(() => button(host, "会话乙").click());
  expect(composer().value).toBe("只发送给乙");
  expect(host.querySelector('[aria-label="待发送图片附件"] img')?.getAttribute("alt")).toBe("b.png");
});

it("FE P1-21 isolates empty-scope drafts and discards an async dispatch whose scope changed", async () => {
  const [a, b] = mockInstances;
  worlds = [a, b];
  const created = deferred<SessionOpen>();
  extraCall = (command, input) => {
    if (command === "ai.session_open" && input.create_if_missing) return created.promise;
  };
  await workspace();
  const switchScope = async (label: string) => {
    await act(() => host.querySelector<HTMLButtonElement>('button[aria-label^="绑定版本，"]')!.click());
    const option = [...host.querySelectorAll<HTMLButtonElement>('[role="option"]')].find((item) =>
      item.textContent?.includes(label))!;
    await act(() => option.click());
  };
  editField(composer(), "甲的草稿");
  attach(testImage("a-scope.png"));
  await submit();
  await switchScope(b.name);
  expect(composer().value).toBe("");
  editField(composer(), "乙的草稿");
  attach(testImage("b-scope.png"));
  await act(() => created.resolve(track(makeSession("created-a", scopeOf(a.id)))));
  expect(sent()).toHaveLength(0);
  expect(composer().value).toBe("乙的草稿");
  expect(host.querySelector('[aria-label="待发送图片附件"] img')?.getAttribute("alt")).toBe("b-scope.png");
  await switchScope(a.name);
  expect(composer().value).toBe("甲的草稿");
  expect(host.querySelector('[aria-label="待发送图片附件"] img')?.getAttribute("alt")).toBe("a-scope.png");
});

it("FE P1-22 speculative prewarming and stale sidebar selections use read-only existing-session opens", async () => {
  const session = track(makeSession("deleted"));
  summaries = [makeSummary(session, "已删除对话")];
  await act(async () => {
    prewarmAssistantPage();
    await vi.dynamicImportSettled();
  });
  expect(api.dmcCall).toHaveBeenCalledWith("ai.session_open", {
    scope: globalScope, session_id: session.session_id, create_if_missing: false,
  });
  expect(peekCached(aiSessionOpenKey(globalScope, session.session_id))).toBeUndefined();
  await workspace();
  await act(() => button(host, "已删除对话").click());
  expect(host.textContent).toContain("已删除");
  await expect(openSession(globalScope, session.session_id)).rejects.toMatchObject({ code: "NOT_FOUND" });
  expect(vi.mocked(api.dmcCall).mock.calls.filter(([command]) => command === "ai.session_open")
    .every(([, params]) => params?.create_if_missing === false)).toBe(true);
});

it.each([
  ["length", "回复已达到模型输出上限，内容未完。", "部分回复"],
  ["content_filter", "模型已过滤此回复，内容可能不完整。", "部分回复\n[模型已过滤此回复，内容可能不完整。]"],
])("displays the provider finish reason %s stored in the diary", async (finish_reason, notice, text) => {
  const session = track(makeSession("finish-reason"));
  session.events.push({
    type: "assistant_text", text, usage: null, finish_reason, created_at: 1, turn_id: "current",
  });
  await mount(chat(session));
  expect(host.textContent).toContain("部分回复");
  expect(host.textContent?.split(notice)).toHaveLength(2);
});

it("rejects preset dispatch when its live navigation target changes while resolving the preset", async () => {
  const session = track(makeSession("stale-preset"));
  const slow = deferred<PresetList>();
  vi.mocked(api.mcHarness.listPresets).mockReturnValue(slow.promise);
  let current = true;
  await mount(chat(session, { isCurrentSession: () => current }));
  editField(composer(), "/stale");
  await submit();
  current = false;
  await act(() => slow.resolve({ revision: 0, presets: [] }));
  expect(sent()).toHaveLength(0);
  expect(composer().value).toBe("/stale");
});
