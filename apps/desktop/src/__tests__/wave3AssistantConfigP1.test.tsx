//! 覆盖新增与编辑的写入边界，以及 AI 关闭时助手轨道和本地模型配置。
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import App from "@/App";
import * as api from "@/api/dmc";
import { mockCall } from "@/api/mock";
import { config } from "@/api/mockConfig";
import { MCP_PRESETS, SKILL_PRESETS, type McpServerView, type SkillRecord } from "@/pages/assistant/pluginTypes";
import { McpPluginsTab } from "@/pages/assistant/tools/McpPluginsTab";
import { SkillsPluginsTab } from "@/pages/assistant/tools/SkillsPluginsTab";
import { aiProfilesKey, invalidatePrefix } from "@/state/dataCache";
import { AppProvider } from "@/state/store";
import { button, editField } from "./wave1bDom";

vi.mock("@/components/HomePoster", async (original) => ({
  ...await original<typeof import("@/components/HomePoster")>(), HomePoster: () => null,
}));

let host: HTMLDivElement;
let root: Root;
const globalScope = { kind: "global" };
const newMcp = { id: MCP_PRESETS[0].id, name: "原服务", description: "", enabled: true,
  transport: { kind: "http", url: "https://example.test/mcp" }, read_only: true };
const newSkill = { id: SKILL_PRESETS[0].id, name: "原技能", description: "", enabled: true,
  scope: globalScope, instructions: "读取本地配置", triggers: [] };

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  host = document.createElement("div");
  document.body.append(host);
  root = createRoot(host);
});

afterEach(async () => {
  await act(() => root.unmount());
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  host.remove();
  await mockCall("ai.mcp_delete", { id: newMcp.id });
  await mockCall("ai.skill_delete", { id: newSkill.id });
});

it("FE P1-23 MCP preset creation rejects a duplicate and existing-editor saves are explicit updates", async () => {
  const existing = await mockCall("ai.mcp_upsert", newMcp) as McpServerView;
  vi.spyOn(api, "dmcCall").mockImplementation((command, params = {}) => mockCall(command, params));
  const onToast = vi.fn();
  await act(() => root.render(<McpPluginsTab servers={[existing]} onToast={onToast} />));
  await act(() => button(host, "＋ " + MCP_PRESETS[0].label).click());
  await act(() => button(host, "保存配置").click());
  expect(api.dmcCall).toHaveBeenLastCalledWith("ai.mcp_upsert", expect.objectContaining({
    id: existing.id, create_only: true,
  }));
  expect(host.querySelector('[role="alert"]')?.textContent).toContain("请换一个 ID");
  const read = async () => (await mockCall("ai.plugins_get", {}) as { mcp_servers: McpServerView[] })
    .mcp_servers.find(({ id }) => id === existing.id);
  expect(await read()).toEqual(existing);
  await act(() => button(host, "编辑").click());
  editField(host.querySelector<HTMLInputElement>('input[placeholder="例如：Context7 文档"]')!, "修改服务");
  await act(() => button(host, "保存配置").click());
  expect(api.dmcCall).toHaveBeenLastCalledWith("ai.mcp_upsert", expect.objectContaining({
    id: existing.id, create_only: false,
  }));
  expect((await read())?.name).toBe("修改服务");
});

it("FE P1-23 Skill presets and typed duplicate IDs are create-only, while Edit uses update mode", async () => {
  const existing = await mockCall("ai.skill_upsert", newSkill) as SkillRecord;
  vi.spyOn(api, "dmcCall").mockImplementation((command, params = {}) => mockCall(command, params));
  const onToast = vi.fn();
  // Treat the already-installed skill as a concurrent update that the current tab has not seen yet.
  await act(() => root.render(<SkillsPluginsTab skills={[]} instances={[]} onToast={onToast} />));
  await act(() => button(host, "＋ " + SKILL_PRESETS[0].name).click());
  expect(api.dmcCall).toHaveBeenLastCalledWith("ai.skill_upsert", expect.objectContaining({
    id: existing.id, create_only: true,
  }));
  expect(onToast).toHaveBeenCalledWith(expect.stringContaining("请换一个 ID"));
  await act(() => root.render(<SkillsPluginsTab skills={[existing]} instances={[]} onToast={onToast} />));
  await act(() => button(host, "＋ 新建 Skill").click());
  editField(host.querySelector<HTMLInputElement>('input[placeholder="例如：崩溃深度排错"]')!, "同名导入");
  editField(host.querySelector<HTMLInputElement>('input[placeholder^="留空按名称生成"]')!, existing.id);
  editField(host.querySelector<HTMLTextAreaElement>("textarea")!, "其它内容");
  await act(() => button(host, "保存 Skill").click());
  expect(api.dmcCall).toHaveBeenLastCalledWith("ai.skill_upsert", expect.objectContaining({
    id: existing.id, create_only: true,
  }));
  expect(host.querySelector('[role="alert"]')?.textContent).toContain("请换一个 ID");
  const read = async () => (await mockCall("ai.plugins_get", {}) as { skills: SkillRecord[] })
    .skills.find(({ id }) => id === existing.id);
  expect(await read()).toEqual(existing);
  await act(() => button(host, "编辑").click());
  editField(host.querySelector<HTMLInputElement>('input[placeholder="例如：崩溃深度排错"]')!, "修改技能");
  await act(() => button(host, "保存 Skill").click());
  expect(api.dmcCall).toHaveBeenLastCalledWith("ai.skill_upsert", expect.objectContaining({
    id: existing.id, create_only: false,
  }));
  expect((await read())?.name).toBe("修改技能");
});

it("FE P1-35 keeps the assistant rail reachable and opens local BYOK without executing AI or changing indicator positioning", async () => {
  const subscribe = vi.spyOn(api, "subscribeDmcEvents").mockResolvedValue(() => {});
  vi.spyOn(api, "fetchPendingApprovals").mockResolvedValue({ l3: [], ai_feedback: [] });
  let aiEnabled = true;
  const status = () => ({ features: { ai_workbench: aiEnabled }, ui_slots: [] });
  const call = vi.spyOn(api, "dmcCall").mockImplementation(async (command, params) => {
    switch (command) {
      case "app.status": return status();
      case "config.get": return { ...config, ai_enabled: aiEnabled };
      case "auth.list": return { accounts: config.accounts, default_account_id: config.default_account_id };
      case "tasks.list_active": return { tasks: [], installing_instances: [] };
      case "ai.profile_list": return { profiles: [], ai_enabled: aiEnabled };
      case "ai.profile_upsert": return { ...params, has_api_key: true };
      case "ai.session_list": return { sessions: [] };
      case "ai.plugins_get": return { builtin_tools: [], mcp_servers: [], skills: [] };
      default: return [];
    }
  });
  invalidatePrefix(aiProfilesKey(), false);
  await act(() => root.render(<AppProvider><App /></AppProvider>));
  const route = host.querySelector<HTMLButtonElement>('[data-tab="assistant"]')!;
  const indicator = host.querySelector<HTMLElement>(".rail-indicator")!;
  expect(route).toBeTruthy();
  await act(() => {
    aiEnabled = false;
    subscribe.mock.calls[0][0]({ topic: "app.capabilities", payload: status() });
    route.click();
  });
  for (let i = 0; i < 3; i++) {
    await act(async () => {
      for (const link of document.head.querySelectorAll("link[data-workspace-style]")) link.dispatchEvent(new Event("load"));
      await vi.dynamicImportSettled();
    });
  }
  const offline = host.querySelector<HTMLElement>('[aria-label="离线助手工作台"]')!;
  expect(host.querySelector("#assistant.page-active")).toBeTruthy();
  expect(offline).toBeTruthy();
  expect(host.querySelector('[role="dialog"]')).toBeNull();
  expect(host.querySelector(".rail-indicator")).toBe(indicator);
  expect(indicator.style.top).toBe(`${parseFloat(route.style.top) - 18}px`);
  expect(indicator.style.transform).toBe("");
  expect(offline.querySelector('[aria-label="输入消息"]')).toBeNull();
  editField(offline.querySelector<HTMLInputElement>('input[name="api_key"]')!, "test-key");
  await act(() => button(offline, "保存档案").click());
  expect(call).toHaveBeenCalledWith("ai.profile_upsert", expect.objectContaining({ api_key: "test-key" }));
  expect(call.mock.calls.map(([command]) => command)).not.toContain("ai.profile_models");
  expect(call.mock.calls.map(([command]) => command)).not.toContain("ai.profile_test");
  expect(call.mock.calls.map(([command]) => command)).not.toContain("ai.send_message");
});
