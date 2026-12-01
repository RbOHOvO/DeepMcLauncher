//! 验证桌面审批的来源、时限、手打规则和原生目录票据的生命周期。
import { act, createElement, createRef, useImperativeHandle, type Ref } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { canDecideL3, L3ApprovalModal } from "@/components/L3ApprovalModal";
import { useDataRootDraft } from "@/state/useDataRootDraft";
import type { PendingL3 } from "@/state/types";

const bridge = vi.hoisted(() => ({
  applyPickedDataRoot: vi.fn(), dmcCall: vi.fn(), resolveL3Approval: vi.fn(),
}));
vi.mock("@/api/dmc", async (original) => ({ ...await original<typeof import("@/api/dmc")>(), ...bridge }));

const queue = { pendingL3: [] as PendingL3[] };
const dismissL3 = vi.fn();
const pushToast = vi.fn();
vi.mock("@/state/store", () => ({
  useAppSelector: (select: (state: typeof queue) => unknown) => select(queue),
  useAppActions: () => ({ dismissL3, pushToast }),
}));

const deadline = 60_000;
function request(command: string, require_typed_confirmation?: boolean): PendingL3 {
  return {
    command, require_typed_confirmation, deadline, fixed_timeout_secs: 60, request_id: "approval-1",
    channel: "desktop_ui", risk_summary: "需要确认", target_summary: "测试版本",
  };
}

const trusted = { isTrusted: true };
let container: HTMLDivElement;
let root: Root;
beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.spyOn(performance, "now").mockReturnValue(1);
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});
afterEach(() => {
  act(() => root.unmount());
  container.remove();
  queue.pendingL3 = [];
  vi.clearAllMocks();
  vi.restoreAllMocks();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

describe("L3 审批", () => {
  it.each(["instance.delete", "instance.remove", "saves.delete", "saves.remove", "saves.restore", "saves.overwrite"])(
    "旧版 %s 请求要求精确输入目标", (command) => {
      const pending = request(command);
      expect(canDecideL3(pending, "Approved", "", trusted)).toBe(false);
      expect(canDecideL3(pending, "Approved", pending.target_summary + " ", trusted)).toBe(false);
      expect(canDecideL3(pending, "Approved", pending.target_summary, trusted)).toBe(true);
      expect(canDecideL3(pending, "Denied", "", trusted)).toBe(true);
    },
  );

  it("使用宿主下发的显式标志；普通的导出操作只需点击确认", () => {
    expect(canDecideL3(request("instance.export"), "Approved", "", trusted)).toBe(true);
    expect(canDecideL3(request("instance.export", false), "Approved", "", trusted)).toBe(true);
    // 新的覆盖类命令即使不在旧版回退表中，也要服从宿主标志。
    const overwrite = request("saves.replace_from_backup", true);
    expect(canDecideL3(overwrite, "Approved", "", trusted)).toBe(false);
    expect(canDecideL3(overwrite, "Approved", overwrite.target_summary, trusted)).toBe(true);
  });

  it.each([request("saves.overwrite", true), request("instance.export", false)])(
    "$command 在截止时刻或之后拒绝真人决议，截止前拒绝合成事件", (pending) => {
      const entered = pending.target_summary;
      for (const decision of ["Approved", "Denied"] as const) {
        vi.mocked(performance.now).mockReturnValue(deadline - 1);
        expect(canDecideL3(pending, decision, entered, trusted)).toBe(true);
        expect(canDecideL3(pending, decision, entered, new MouseEvent("click"))).toBe(false);
        vi.mocked(performance.now).mockReturnValue(deadline);
        expect(canDecideL3(pending, decision, entered, trusted)).toBe(false);
      }
    },
  );

  it("弹窗按钮和 Escape 接到合成事件后均不提交；恢复可见时向宿主报告超时", async () => {
    vi.useFakeTimers({ toFake: ["setInterval", "clearInterval"] });
    queue.pendingL3 = [request("instance.export", false)];
    bridge.resolveL3Approval.mockResolvedValue(true);
    act(() => root.render(createElement(L3ApprovalModal)));
    const dialog = container.querySelector<HTMLElement>('[role="alertdialog"]')!;
    const buttons = Array.from(dialog.querySelectorAll("button"));
    expect(buttons).toHaveLength(2);
    expect(buttons.every((button) => !button.disabled)).toBe(true);
    act(() => {
      for (const button of buttons) button.click();
      dialog.dispatchEvent(new KeyboardEvent("keydown", { bubbles: true, key: "Escape" }));
    });
    expect(bridge.resolveL3Approval).not.toHaveBeenCalled();
    vi.mocked(performance.now).mockReturnValue(deadline);
    await act(async () => { document.dispatchEvent(new Event("visibilitychange")); });
    expect(bridge.resolveL3Approval.mock.calls).toEqual([["approval-1", "Timeout"]]);
    expect(buttons.every((button) => button.disabled)).toBe(true);
  });
});

type Draft = ReturnType<typeof useDataRootDraft>;
function DraftProbe({ ref }: { ref: Ref<Draft> }) {
  const draft = useDataRootDraft("initial-root");
  useImperativeHandle(ref, () => draft, [draft]);
  return null;
}
function selectedDraft() {
  const ref = createRef<Draft>();
  act(() => root.render(createElement(DraftProbe, { ref })));
  act(() => ref.current!.select({ path: "picked-root", ticket_id: "native-ticket" }));
  expect(ref.current!.hasTicket).toBe(true);
  return ref;
}

describe("数据目录草稿", () => {
  it("原生选择用一次性票据提交", async () => {
    const ref = selectedDraft();
    await act(() => ref.current!.save());
    expect(bridge.applyPickedDataRoot.mock.calls).toEqual([["native-ticket"]]);
    expect(bridge.dmcCall).not.toHaveBeenCalled();
    expect(ref.current!.hasTicket).toBe(false);
  });

  it.each(["APPROVAL_DENIED", "APPROVAL_TIMEOUT", "SANDBOX_VIOLATION"])(
    "%s 后释放已消费的票据，允许重新选择并确认", async (code) => {
      const ref = selectedDraft();
      let reject!: (reason: unknown) => void;
      bridge.applyPickedDataRoot.mockReturnValueOnce(new Promise<void>((_, fail) => { reject = fail; }));
      const pending = ref.current!.save();
      expect(ref.current!.hasTicket).toBe(true);
      await act(async () => {
        reject({ code, message: "目录设置未保存。", retryable: false });
        await expect(pending).rejects.toMatchObject({ code, hint: expect.stringContaining("重新选择目录") });
      });
      expect(ref.current!.hasTicket).toBe(false);
      expect(ref.current!.path).toBe("initial-root");
      act(() => ref.current!.select({ path: "picked-root", ticket_id: "fresh-ticket" }));
      await act(() => ref.current!.save());
      expect(bridge.applyPickedDataRoot.mock.calls).toEqual([["native-ticket"], ["fresh-ticket"]]);
      expect(bridge.dmcCall).not.toHaveBeenCalled();
      expect(ref.current!.hasTicket).toBe(false);
    },
  );

  it("手改后即使改回原路径，也必须经常规 config.update", async () => {
    const ref = selectedDraft();
    act(() => ref.current!.edit("manual-root"));
    expect(ref.current!.hasTicket).toBe(false);
    await act(() => ref.current!.save());
    act(() => ref.current!.edit("picked-root"));
    await act(() => ref.current!.save());
    expect(bridge.applyPickedDataRoot).not.toHaveBeenCalled();
    expect(bridge.dmcCall.mock.calls).toEqual([
      ["config.update", { data_root: "manual-root" }], ["config.update", { data_root: "picked-root" }],
    ]);
  });

  it("原生提交完成时保留等待期间手改的新路径", async () => {
    const ref = selectedDraft();
    let finish!: () => void;
    bridge.applyPickedDataRoot.mockReturnValueOnce(new Promise<void>((resolve) => { finish = resolve; }));
    const saving = ref.current!.save();
    act(() => ref.current!.edit("new-root"));
    await act(async () => { finish(); await saving; });
    expect(ref.current!.path).toBe("new-root");
    expect(ref.current!.hasTicket).toBe(false);
    await act(() => ref.current!.save());
    expect(bridge.dmcCall.mock.calls).toEqual([["config.update", { data_root: "new-root" }]]);
  });
});
