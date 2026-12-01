/** 从市场页码和抽屉安装按钮验证双源可达边界、手动下载回退与部分完成提示。 */
import { act, createElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import * as api from "@/api/dmc";
import type { ContentSearchResponse, InstanceRecord } from "@/api/types";
import { installOutcome } from "@/pages/downloads/installOutcome";
import { MarketPagination, marketPageCount } from "@/pages/downloads/MarketPagination";
import ProjectDrawer from "@/pages/downloads/ProjectDrawer";
import type { Category } from "@/pages/downloads/navigation";

const actions = {
  pushToast: vi.fn(),
  refreshAll: vi.fn(),
  setSelectedInstanceId: vi.fn(),
  navigate: vi.fn(),
};
vi.mock("@/state/store", () => ({ useAppActions: () => actions }));

const release = {
  id: "build-1", version_number: "1.0", date_published: "2026-01-01",
  loaders: ["fabric"], game_versions: ["1.21.4"],
};
vi.mock("@/pages/downloads/query", () => ({
  useDownloadQuery: (command: string) => ({
    loading: false,
    data: command === "content.list_versions" ? [release] : undefined,
  }),
}));

let root: Root;
let host: HTMLDivElement;
let target: InstanceRecord;
beforeEach(async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  host = document.createElement("div");
  root = createRoot(host);
  [target] = await api.dmcCall<InstanceRecord[]>("instance.list");
});
afterEach(() => {
  act(() => root.unmount());
  vi.clearAllMocks();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe("市场分页", () => {
  it("双源上限决定实际末页，单源和旧响应保留各自报告的总数", async () => {
    expect(marketPageCount(12_480, 2_000)).toBe(100);
    expect(marketPageCount(12_480)).toBe(624);
    expect(marketPageCount(81, 100)).toBe(5);
    expect(marketPageCount(81, 0)).toBe(1);
    const page = await api.dmcCall<ContentSearchResponse>("content.search", { limit: 1, project_type: "mod" });
    expect(page.reachable_total).toBe(page.total_hits);
    expect(page.hits).toHaveLength(1);
  });

  it("末页没有越界按钮并显示总数与可翻阅范围", () => {
    act(() => root.render(createElement(MarketPagination, {
      page: 100, totalHits: 12_480, reachableTotal: 2_000, totalPages: 100, loading: false, onSelect: vi.fn(),
    })));
    expect(host.textContent).toContain("共 12,480 项");
    expect(host.textContent).toContain("当前可翻阅前 2,000 项");
    expect(host.querySelector("button[aria-current=page]")?.textContent).toBe("100");
    expect(host.querySelector<HTMLButtonElement>(".dl-pager-controls button:last-child")?.disabled).toBe(true);
  });
});

const fallback = "https://modrinth.com/mod/demo/version/build-1";
describe("安装回执", () => {
  it.each([
    { installed: false },
    { installed: false, requires_manual_download: true },
    { installed: true, requires_manual_download: true, skipped_curseforge_files: 3 },
  ])("手动标志优先于安装和跳过数量", (receipt) => {
    expect(installOutcome(receipt)).toEqual({ kind: "manual", downloadUrl: undefined });
  });

  it("外链无效时回退发布页，旧版成功回执仍被识别", () => {
    expect(installOutcome({ installed: false, external_download_url: "https://user@host.test/file" }, fallback))
      .toEqual({ kind: "manual", downloadUrl: fallback });
    expect(installOutcome({ installed: false, external_download_url: "file:///tmp" }, "javascript:void(0)"))
      .toEqual({ kind: "manual", downloadUrl: undefined });
    expect(installOutcome({})).toEqual({ kind: "complete" });
  });
});

function renderDrawer(category: Category, selected = target) {
  act(() => root.render(createElement(ProjectDrawer, {
    category, target: selected, onClose: vi.fn(),
    choice: { id: "demo", title: "演示资源", slug: "demo", source: "modrinth", projectType: category, description: "" },
  })));
}

async function clickInstall() {
  const button = host.querySelector<HTMLButtonElement>("button.cta");
  expect(button?.disabled).toBe(false);
  await act(async () => { button!.click(); });
}

describe("抽屉安装按钮", () => {
  it.each(["mod", "shader", "resourcepack", "datapack", "modpack"] as const)(
    "%s 收到手动回执只引导下载，不显示已安装或刷新版本",
    async (category) => {
      const url = "https://pan.example.org/s/demo";
      const call = vi.spyOn(api, "dmcCall")
        .mockResolvedValueOnce({ installed: false, requires_manual_download: true, external_download_url: url })
        .mockResolvedValueOnce({ opened: true });
      renderDrawer(category);
      await clickInstall();
      expect(call.mock.calls[0][0]).toBe(category === "mod" ? "mod.install" : "content.install");
      expect(call).toHaveBeenCalledWith("system.open_url", { url });
      expect(actions.pushToast).toHaveBeenCalledWith({ tone: "info", message: expect.stringContaining("第三方直链下载") });
      expect(actions.refreshAll).not.toHaveBeenCalled();
      expect(actions.setSelectedInstanceId).not.toHaveBeenCalled();
      expect(host.textContent).not.toContain("已安装");
    },
  );

  it("部分完成后切到新建版本仍保留已安装标记和补齐数量", async () => {
    vi.spyOn(api, "dmcCall").mockResolvedValue({
      installed: true, skipped_curseforge_files: 3, instance_id: "new-version", name: "新整合包",
    });
    renderDrawer("modpack");
    await clickInstall();
    expect(actions.pushToast).toHaveBeenCalledWith({ tone: "success", message: expect.stringContaining("补齐 3 个") });
    expect(actions.setSelectedInstanceId).toHaveBeenCalledWith("new-version");
    renderDrawer("modpack", { ...target, id: "new-version" });
    expect(host.textContent).toContain("已安装");
  });

  it("完整安装显示成功，按钮进入已安装状态", async () => {
    vi.spyOn(api, "dmcCall").mockResolvedValue({ installed: true, requires_manual_download: false });
    renderDrawer("mod");
    await clickInstall();
    expect(actions.pushToast).toHaveBeenCalledWith({ tone: "success", message: expect.stringContaining(target.name) });
    expect(actions.refreshAll).toHaveBeenCalled();
    expect(host.textContent).toContain("已安装");
  });
});
