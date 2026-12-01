/** 通过实际对话区检查历史轮的渲染次数、引用和编辑后分叉，覆盖高频流式输入。 */
import { act, type ComponentProps } from "react";
import { invoke } from "@tauri-apps/api/core";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { ContextMenuProvider } from "@/components/ContextMenu";
import { TurnBlocks } from "@/pages/assistant/chat/ChatBlocks";
import { ChatStream } from "@/pages/assistant/chat/ChatStream";
import { ComposerInput } from "@/pages/assistant/ComposerInput";
import { initialPreviewProfiles } from "@/pages/assistant/previewFixtures";
import type { SessionOpen } from "@/pages/assistant/sessionTypes";
import type { TurnJob } from "@/pages/assistant/turnStream";
import { historyTimeline } from "@/pages/assistant/chatRecords";
import { useAssistantNavigation } from "@/pages/assistant/useAssistantNavigation";
import { useAssistantSessions } from "@/pages/assistant/useAssistantSessions";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));

const stream = vi.hoisted(() => ({
  current: undefined as TurnJob | undefined,
  listeners: new Set<() => void>(),
}));

vi.mock("@/pages/assistant/turnStream", async (importOriginal) => ({
  ...await importOriginal<typeof import("@/pages/assistant/turnStream")>(),
  streamFor: () => stream.current,
  subscribeTurn: (_key: string, listener: () => void) => {
    stream.listeners.add(listener);
    return () => stream.listeners.delete(listener);
  },
}));
vi.mock("@/state/store", () => {
  const store = {
    state: { pendingAiFeedback: new Map(), instances: [] },
    subscribeAiStream: () => () => {}, refreshAll: vi.fn(), reconcilePendingApprovals: vi.fn(),
  };
  return {
    useAppSelector: (select: (state: typeof store.state) => unknown) => select(store.state),
    useAppActions: () => store,
  };
});
vi.mock("@/pages/assistant/chat/ChatBlocks", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/pages/assistant/chat/ChatBlocks")>();
  return { ...actual, TurnBlocks: vi.fn(actual.TurnBlocks) };
});
vi.mock("@/pages/assistant/ComposerInput", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/pages/assistant/ComposerInput")>();
  return { ...actual, ComposerInput: vi.fn(actual.ComposerInput) };
});

const session: SessionOpen = {
  scope: { kind: "global" }, session_id: "chat", can_undo: false, latest_turn_snapshot_ref: null,
  events: [
    { type: "session_meta", scope: { kind: "global" }, session_id: "chat", created_at: 0, forked_from: null },
    { type: "user_input", turn_id: "history", text: "原问题", created_at: 1, attached_run_id: null },
    { type: "assistant_text", turn_id: "history", text: "旧回答", usage: null, created_at: 2 },
  ],
};

let host: HTMLDivElement;
let root: Root;

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.clearAllMocks();
  stream.current = undefined;
  host = document.createElement("div");
  document.body.append(host);
  root = createRoot(host);
});

afterEach(() => {
  act(() => root.unmount());
  host.remove();
  vi.unstubAllGlobals();
});

type ChatProps = ComponentProps<typeof ChatStream>;

function ChatWithSessions(props: ChatProps) {
  const navigation = useAssistantNavigation({ active: true, instances: [], selectedInstanceId: null, assistantTarget: null, consumeAssistantTarget: () => {} });
  const { branchAndSend } = useAssistantSessions(navigation, props.onToggleTools, props.chosenProfile, props.mode, props.effort);
  return <ChatStream {...props} onBranchSend={branchAndSend} />;
}

function mountChat(initial = session, withSessions = false) {
  const profile = initialPreviewProfiles[0][1];
  const noop = () => {};
  const props: ComponentProps<typeof ChatStream> = {
    initial, expectedScope: initial.scope, title: "对话", scopeLabel: "全局", archived: false,
    sidebarCollapsed: false, profiles: [profile], chosenProfile: profile.id, mode: "default", effort: "auto",
    onSelectProfile: noop, onMode: noop, onEffort: noop, onToggleSidebar: noop, onToggleTools: noop,
    onOpenMemory: noop, onSettled: noop, onCreate: noop, onToggleArchive: noop, onFork: noop,
    onBranchSend: vi.fn(), onConfigure: noop, onOpenVersion: noop, onToast: noop, onTelemetry: noop,
  };
  act(() => root.render(<ContextMenuProvider>
    {withSessions ? <ChatWithSessions {...props} /> : <ChatStream {...props} />}
  </ContextMenuProvider>));
  return props;
}

function inputText(textarea: HTMLTextAreaElement, value: string) {
  // 原生 setter 绕过 React 的上次输入值缓存，以模拟来自浏览器的真实 input 事件。
  act(() => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(textarea, value);
    textarea.dispatchEvent(new Event("input", { bubbles: true }));
  });
}

function click(label: string) {
  const button = [...host.querySelectorAll("button")].find((button) => button.textContent === label);
  expect(button).toBeDefined();
  act(() => button!.click());
}

it("输入草稿和同一轮的后续流式增量均跳过历史排版", () => {
  mountChat();
  const composer = host.querySelector<HTMLTextAreaElement>('[aria-label="输入消息"]')!;
  const historicRenders = () => vi.mocked(TurnBlocks).mock.calls.filter(([props]) => !props.isLive).length;
  const initialCount = historicRenders();
  expect(initialCount).toBeGreaterThan(0);

  inputText(composer, "草稿");
  click("引用");
  expect(composer.value).toBe("草稿> 旧回答\n\n");
  expect(historicRenders()).toBe(initialCount);

  const running: TurnJob = { id: 1, base: session, running: true, input: "下一问", events: [] };
  act(() => {
    stream.current = running;
    stream.listeners.forEach((notify) => notify());
  });
  // 进入运行态会锁住历史操作按钮。后续同一轮的文本增量只应触碰实时消息。
  const lockedCount = historicRenders();
  const composerCount = vi.mocked(ComposerInput).mock.calls.length;
  act(() => {
    stream.current = {
      ...running, events: [{ kind: "text", delta: "新回答", session_id: session.session_id, turn_id: "now" }],
    };
    stream.listeners.forEach((notify) => notify());
  });
  expect(host.textContent).toContain("新回答");
  expect(historicRenders()).toBe(lockedCount);
  expect(vi.mocked(ComposerInput).mock.calls).toHaveLength(composerCount);
});

it("编辑历史提问后从其前一条记录分叉，保留输入栏自己的草稿", async () => {
  const { onBranchSend, chosenProfile } = mountChat();
  const composer = host.querySelector<HTMLTextAreaElement>('[aria-label="输入消息"]')!;
  inputText(composer, "暂存");
  click("编辑");
  const edit = host.querySelector<HTMLTextAreaElement>("form textarea")!;
  expect(edit.value).toBe("原问题");
  inputText(edit, "新问题");
  await act(async () => {
    edit.form!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
  });
  expect(onBranchSend).toHaveBeenCalledWith(session, 0, "新问题", chosenProfile, undefined,
    { preset: undefined, attachedRunId: undefined, repairMode: false });
  expect(composer.value).toBe("暂存");
});

function nativeSession(source: SessionOpen) {
  vi.stubGlobal("__TAURI_INTERNALS__", {});
  const fork = { ...source, session_id: source.session_id + "-fork", events: [] };
  vi.mocked(invoke).mockImplementation(async (_cmd, args) => {
    const request = args as { command: string; params: { session_id?: string } };
    switch (request.command) {
      case "ai.session_list": return { ok: true, result: { sessions: [] } };
      case "ai.presets_list": return { ok: true, result: { presets: [], revision: 0 } };
      case "ai.workspace_files": return { ok: true, result: { files: [] } };
      case "ai.session_fork": return { ok: true, result: fork };
      case "ai.session_open": return { ok: true, result: request.params.session_id === fork.session_id ? fork : source };
      case "ai.session_compact": return { ok: true, result: { message: "已压缩" } };
      case "ai.send_message": return { ok: true, result: { status: { kind: "completed" }, turn_snapshot_refs: [] } };
      default: throw new Error(request.command);
    }
  });
  return fork;
}

it.each([true, false])("手动压缩沿用本会话模型，旧日记使用选中模型（有档案记录 %s）", async (recorded) => {
  const source: SessionOpen = { ...session, events: [
    session.events[0],
    ...(recorded ? [{ type: "turn_profile_selected" as const, turn_id: "history", profile_id: "secondary" }] : []),
    ...session.events.slice(1),
    { type: "user_input", turn_id: "next", text: "第二问", created_at: 2, attached_run_id: null },
    { type: "turn_profile_selected", turn_id: "torn", profile_id: "other" },
  ] };
  nativeSession(source);
  const { chosenProfile } = mountChat(source);
  await act(async () => click("压缩"));
  expect(invoke).toHaveBeenCalledWith("dmc_call", expect.objectContaining({
    command: "ai.session_compact",
    params: { scope: source.scope, session_id: source.session_id, profile_id: recorded ? "secondary" : chosenProfile },
  }));
});

it("从排错会话首轮重试时将运行记录及副本保护交给新分支", async () => {
  const scope = { kind: "instance", instance_id: "repair-world" } as const;
  const source: SessionOpen = { ...session, scope, events: [
    { type: "session_meta", scope, session_id: session.session_id, created_at: 0, forked_from: null },
    { type: "repair_mode_enabled", turn_id: "first", instance_id: scope.instance_id, created_at: 1 },
    { type: "turn_preset_applied", turn_id: "first", id: "builtin.crash", template_revision: 1, instruction: "排错" },
    { type: "user_input", turn_id: "first", text: "请排查崩溃", created_at: 1, attached_run_id: "crashed-run" },
    { type: "user_input", turn_id: "second", text: "继续", created_at: 2, attached_run_id: null },
  ] };
  expect(historyTimeline(source)).toMatchObject([
    { repairMode: true, attachedRunId: "crashed-run" },
    { repairMode: true, attachedRunId: undefined },
  ]);
  const fork = nativeSession(source);
  const { chosenProfile } = mountChat(source, true);
  await act(async () => click("重试"));
  expect(invoke).toHaveBeenCalledWith("dmc_call", expect.objectContaining({ command: "ai.session_fork",
    params: { scope, source_session_id: source.session_id, from_seq: 1 } }));
  expect(invoke).toHaveBeenCalledWith("dmc_call", expect.objectContaining({ command: "ai.send_message",
    params: expect.objectContaining({ scope, session_id: fork.session_id, text: "请排查崩溃", profile_id: chosenProfile,
      preset_id: "builtin.crash", attached_run_id: "crashed-run", repair_mode: true }) }));
});
