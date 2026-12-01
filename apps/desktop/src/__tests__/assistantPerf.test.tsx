//! Exercise the stream publisher and React turn layout together under sustained token delivery.
import { act, type ComponentProps } from "react";
import { createRoot } from "react-dom/client";
import { expect, it, vi } from "vitest";
import type { AiStreamDeltaEvent } from "@/api/eventTypes";
import { dmcCall } from "@/api/dmc";
import { ContextMenuProvider } from "@/components/ContextMenu";
import { TurnBlocks } from "@/pages/assistant/chat/ChatBlocks";
import { ChatStream } from "@/pages/assistant/chat/ChatStream";
import { initialPreviewProfiles } from "@/pages/assistant/previewFixtures";
import { sessionKey, type SessionOpen, type TurnOutcome } from "@/pages/assistant/sessionTypes";
import { clearTurnState, startTurn } from "@/pages/assistant/turnStream";

vi.mock("@/api/dmc", async (load) => ({
  ...await load<typeof import("@/api/dmc")>(), dmcCall: vi.fn(),
}));
vi.mock("@/state/store", () => {
  const actions = { refreshAll: vi.fn(), reconcilePendingApprovals: vi.fn() };
  const state = { pendingAiFeedback: new Map() };
  return { useAppActions: () => actions, useAppSelector: (select: (s: typeof state) => unknown) => select(state) };
});
vi.mock("@/pages/assistant/chat/ChatBlocks", async (load) => {
  const actual = await load<typeof import("@/pages/assistant/chat/ChatBlocks")>();
  return { ...actual, TurnBlocks: vi.fn(actual.TurnBlocks) };
});
vi.mock("@/pages/assistant/ComposerInput", () => ({ ComposerInput: () => null }));

it("batches 125 deltas per second, isolates completed turns and flushes the tail before diary reload", async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.useFakeTimers();
  const session: SessionOpen = {
    scope: { kind: "global" }, session_id: "burst", events: [], can_undo: false, latest_turn_snapshot_ref: null,
  };
  for (let i = 0; i < 20; i++) {
    session.events.push(
      { type: "user_input", turn_id: String(i), text: "提问", created_at: i, attached_run_id: null },
      { type: "assistant_text", turn_id: String(i), text: "**历史** " + i, created_at: i, usage: null },
    );
  }
  let emit!: (e: AiStreamDeltaEvent) => void;
  let finish!: (v: TurnOutcome) => void;
  let reopen!: (v: SessionOpen) => void;
  vi.mocked(dmcCall)
    .mockReturnValueOnce(new Promise<TurnOutcome>((resolve) => { finish = resolve; }))
    .mockReturnValueOnce(new Promise<SessionOpen>((resolve) => { reopen = resolve; }));
  const noop = () => {};
  const profile = initialPreviewProfiles[0][1];
  const props: ComponentProps<typeof ChatStream> = {
    initial: session, expectedScope: session.scope, title: "会话", scopeLabel: "全局", archived: false,
    sidebarCollapsed: false, profiles: [profile], chosenProfile: profile.id, mode: "default", effort: "auto",
    onSelectProfile: noop, onMode: noop, onEffort: noop, onToggleSidebar: noop, onToggleTools: noop,
    onOpenMemory: noop, onSettled: noop, onCreate: noop, onToggleArchive: noop, onFork: noop,
    onBranchSend: noop, onConfigure: noop, onOpenVersion: noop, onToast: noop, onTelemetry: noop,
  };
  const host = document.createElement("div");
  const root = createRoot(host);
  const send = (kind: "text" | "reasoning", delta: string) =>
    emit({ kind, delta, session_id: session.session_id, turn_id: "tail" });
  const blocks = vi.mocked(TurnBlocks);
  try {
    act(() => root.render(<ContextMenuProvider><ChatStream {...props} /></ContextMenuProvider>));
    act(() => startTurn(session, "新问题", profile.id, "default", "auto", (listener) => {
      emit = listener;
      return noop;
    }));
    expect(host.querySelectorAll("article")).toHaveLength(21);
    blocks.mockClear();
    for (let i = 0; i < 125; i++) {
      act(() => {
        send(i < 25 ? "reasoning" : "text", "x");
        vi.advanceTimersByTime(8);
      });
    }
    const historical = blocks.mock.calls.filter(([props]) => !props.isLive).length;
    expect(historical).toBe(0);
    expect(blocks.mock.calls.length).toBe(25);

    await act(async () => {
      send("text", "尾");
      finish({ turn_id: "tail", text: "", usage: [], status: { kind: "completed" }, turn_snapshot_refs: [] });
    });
    expect(host.textContent).toContain("x".repeat(100) + "尾");
    expect(blocks.mock.calls).toHaveLength(26);
    // Telemetry in the workspace can also refresh action closures while the tail is running.
    act(() => root.render(<ContextMenuProvider>
      <ChatStream {...props} onBranchSend={vi.fn()} onFork={vi.fn()} />
    </ContextMenuProvider>));
    expect(blocks.mock.calls.filter(([props]) => !props.isLive)).toHaveLength(0);
    await act(async () => reopen({ ...session, events: [...session.events,
      { type: "user_input", turn_id: "tail", text: "新问题", created_at: 21, attached_run_id: null },
      { type: "assistant_text", turn_id: "tail", text: "已落盘", usage: null, created_at: 22 },
    ] }));
    expect(host.textContent).toContain("已落盘");
  } finally {
    act(() => root.unmount());
    clearTurnState(sessionKey(session.scope, session.session_id));
    vi.useRealTimers();
    vi.unstubAllGlobals();
  }
});
