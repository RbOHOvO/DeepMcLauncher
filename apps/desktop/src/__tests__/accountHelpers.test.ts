/** 覆盖启动器的账号解析，并从首页启动按钮验证失效绑定的两条恢复路径。 */
import { act, createElement } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { AccountRecord } from "@/api/types";
import { mockInstances } from "@/api/mockData";
import { resolveActiveAccount } from "@/components/accountHelpers";
import { clearCapturedBinding, snapshotBinding } from "@/components/accountBinding";
import { HomeDock } from "@/components/HomeDock";
import { initialState } from "@/state/reducer";

const alice: AccountRecord = {
  id: "alice", username: "Alice", kind: "offline", uuid: "a", updated_at: "",
  skin_url: "https://textures.minecraft.net/texture/example",
};
const bob: AccountRecord = { ...alice, id: "bob", username: "Bob", uuid: "b" };
const accounts = [alice, bob];
const boundTo = (id: string) => ({ account: { override_account_id: id } });
const instance = { ...mockInstances[0], ...boundTo("removed") };

describe("解析当前版本启动账号", () => {
  it("bound 选择版本绑定的人，同时保留全局默认账号", () => {
    expect(resolveActiveAccount(accounts, alice.id, boundTo(" bob "))).toEqual({
      status: "bound", active: bob, overrideAccount: bob, defaultAccount: alice,
    });
  });

  it("bound_missing 保留失效 ID，绝不回落到默认账号", () => {
    const result = resolveActiveAccount(accounts, alice.id, instance);
    expect(result).toMatchObject({ status: "bound_missing", missingOverrideId: "removed", defaultAccount: alice });
    expect(result.active).toBeUndefined();
    expect(result.overrideAccount).toBeUndefined();
  });

  it("default 在无绑定时使用明确配置的全局账号", () => {
    expect(resolveActiveAccount(accounts, bob.id, boundTo(" "))).toEqual({
      status: "default", active: bob, defaultAccount: bob,
    });
  });

  it.each([null, "unknown"])("none 在默认 ID %s 无法解析时不冒用名册第一人", (id) => {
    const result = resolveActiveAccount(accounts, id);
    expect(result.status).toBe("none");
    expect(result.active).toBeUndefined();
  });
});

const bridge = vi.hoisted(() => ({ call: vi.fn(), launch: vi.fn(), toast: vi.fn() }));
vi.mock("@/api/dmc", async (original) => ({
  ...await original<typeof import("@/api/dmc")>(), dmcCall: bridge.call,
}));
vi.mock("@/pages/versions/runHistory", async (original) => ({
  ...await original<typeof import("@/pages/versions/runHistory")>(), launchGame: bridge.launch,
}));
vi.mock("@/state/store", () => ({
  useInstallingTaskInstanceIds: () => new Set<string>(),
  useAppSelector: (select: (state: typeof initialState) => unknown) => select({
    ...initialState, instances: [instance], accounts: { accounts, default_account_id: alice.id },
  }),
  useAppActions: () => ({
    pushToast: bridge.toast, refreshAll: async () => {},
  }),
}));

afterEach(() => {
  vi.clearAllMocks();
  vi.unstubAllGlobals();
});

describe("首页修复失效绑定", () => {
  it.each(["恢复默认账号", "选择现有账号"])("%s 会清空当前版本绑定", async (action) => {
    vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
    bridge.call.mockResolvedValue([]);
    const host = document.createElement("div");
    document.body.append(host);
    const root = createRoot(host);
    try {
      await act(() => root.render(createElement(HomeDock, { active: true, instance, position: 0, inert: false })));
      const accountButton = host.querySelector(".account.account-missing");
      expect(accountButton?.textContent).toContain("绑定账号已移除");
      expect(accountButton?.textContent).toContain("点击重新选择");
      expect(accountButton?.querySelector("img, image")).toBeNull();
      await act(() => host.querySelector<HTMLButtonElement>("#launch")!.click());
      await act(() => vi.dynamicImportSettled());
      expect(bridge.launch).not.toHaveBeenCalled();
      const panel = host.querySelector<HTMLElement>('#panel')!;
      expect(panel.hidden).toBe(false);
      expect(panel.textContent).toContain("当前版本原绑定的账号已被移除");
      expect(bridge.toast).toHaveBeenCalledWith(expect.objectContaining({
        message: "当前版本绑定的账号已被移除，请先重新选择账号",
      }));

      // 点击原本就是全局默认的人，也必须把失效的版本绑定清除。
      const button = action === "选择现有账号" ? panel.querySelector<HTMLButtonElement>(".acc-item")
        : [...panel.querySelectorAll("button")].find((item) => item.textContent === action);
      await act(() => button!.click());
      expect(bridge.call).toHaveBeenCalledWith("instance.update", {
        instance_id: instance.id, mutation_rev: instance.mutation_rev, account: { override_account_id: "" },
      });
      if (action === "选择现有账号") expect(bridge.call).toHaveBeenCalledWith("auth.set_default", { account_id: alice.id });
      else expect(bridge.call).not.toHaveBeenCalledWith("auth.set_default", expect.anything());
    } finally {
      act(() => root.unmount());
      host.remove();
    }
  });

  it("等待登录时版本修订号变更，保留玩家的新设置", async () => {
    const target = snapshotBinding(instance)!;
    await expect(clearCapturedBinding(target, [{ ...instance, mutation_rev: target.mutationRev + 1 }]))
      .rejects.toThrow("设置已变更");
    expect(bridge.call).not.toHaveBeenCalled();
  });
});
